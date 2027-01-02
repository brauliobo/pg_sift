use crate::plan::abi::star::{CSiftStarRow, SSC_F64, SSC_STR, star_dense_has, star_period};
use crate::plan::star::exec::{
    sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers, sift_star_dim_add, sift_star_dim_init, sift_star_table_est,
    star_dim_add_key,
};
use crate::plan::star::probe::{sift_star_dim_splits, sift_star_row_part};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::plan_star::{CSiftStarDim, CSiftStarShape};
use sift_pg_agg_exec::spill::set::SpillPartitions;
use sift_pg_base::pg::{McxtOps, McxtRef, PgOwned};
use sift_pg_base::zero::FromZeros;
/// The rows of a dimension that does not fit its budget.
#[derive(Debug, Default)]
pub struct StarRadix {
    parts: Option<SpillPartitions>,
    nulls: Option<SpillPartitions>,
    nparts: u32,
    nnull: u32,
    nrows: u64,
    bytes: u64,
    record: Vec<u8>,
}
/// What a pass reads of a partition.
#[derive(Copy, Clone, Debug)]
pub struct RadixPass {
    /// As many rows as fit, and the others in later passes.
    pub chunked: bool,
    pub from_start: bool,
    pub in_keys: bool,
}
/// The place of the store of one dimension in a star run; zeroed memory is an empty one.
#[repr(transparent)]
#[derive(Debug)]
pub struct RadixSlot(*mut c_void);
impl RadixSlot {
    pub fn get(&mut self) -> Option<&mut StarRadix> {
        // SAFETY: only `open` fills the slot, and its caller promised that the memory of the store outlives it.
        ptr::NonNull::new(self.0).and_then(|p| unsafe { PgOwned::try_from_opaque(p) })?.into_mut()
    }
    pub fn has_nulls(&self) -> bool {
        // SAFETY: as in `get`, and a borrow that `get` gave out would hold the slot.
        ptr::NonNull::new(self.0)
            .and_then(|p| unsafe { PgOwned::<StarRadix>::try_from_opaque(p) })
            .is_some_and(|mut store| store.get().is_some_and(|store| store.nulls.is_some()))
    }
    /// The store, made in `cx` when there is none.
    pub fn open(&mut self, cx: McxtRef<'_>) -> Result<&mut StarRadix, SiftError> {
        if self.0.is_null() {
            self.0 = cx.own(StarRadix::default())?.as_opaque();
        }
        self.get().ok_or_else(|| SiftError::invariant("star join: the rows of a dimension are gone"))
    }
    /// Gives the store back. True when there was one.
    pub fn close(&mut self) -> bool {
        let store = core::mem::replace(&mut self.0, ptr::null_mut());
        // SAFETY: as in `get`; the slot is empty now, so nothing reads the store again.
        unsafe { PgOwned::<StarRadix>::from_opaque(store) }.ok().and_then(PgOwned::take).is_some()
    }
}
#[derive(Clone, Copy)]
enum Cells {
    Key,
    Payload,
}
impl Cells {
    fn classes(self, sh: &CSiftStarShape) -> &[u32] {
        match self {
            Self::Key => &sh.kcls[..sh.nkeys as usize],
            Self::Payload => &sh.pcls[..sh.npay as usize],
        }
    }
    fn encode(self, buf: &mut Vec<u8>, sh: &CSiftStarShape, row: &CSiftStarRow) {
        let (null, len, str_p, ival) = match self {
            Self::Key => (&row.key_null[..], &row.key_len[..], &row.key_p[..], &row.key_i[..]),
            Self::Payload => (&row.pay_null[..], &row.pay_len[..], &row.pay_p[..], &row.pay_i[..]),
        };
        for (i, &class) in self.classes(sh).iter().enumerate() {
            let isnull = u8::from(null[i]);
            buf.push(isnull);
            if isnull != 0 {
                continue;
            }
            if class == SSC_STR {
                buf.extend_from_slice(&len[i].to_ne_bytes());
                if len[i] > 0 {
                    buf.extend_from_slice(unsafe { crate::guard::opt_slice(str_p[i].cast::<u8>(), len[i] as usize) });
                }
            } else {
                buf.extend_from_slice(&ival[i].to_ne_bytes());
            }
        }
    }
}
fn encode_row(buf: &mut Vec<u8>, sh: &CSiftStarShape, row: &CSiftStarRow) {
    buf.clear();
    Cells::Key.encode(buf, sh, row);
    if star_period(sh.mode) {
        buf.push(u8::from(row.lo_null));
        buf.push(u8::from(row.hi_null));
        buf.extend_from_slice(&row.lo.to_ne_bytes());
        buf.extend_from_slice(&row.hi.to_ne_bytes());
    }
    Cells::Payload.encode(buf, sh, row);
}
fn split<'a>(from: &mut &'a [u8], len: usize) -> Result<&'a [u8], SiftError> {
    let (now, later) =
        from.split_at_checked(len).ok_or_else(|| SiftError::invariant("star join: a spilled row is too short"))?;
    *from = later;
    Ok(now)
}
fn split_array<const N: usize>(from: &mut &[u8]) -> Result<[u8; N], SiftError> {
    let mut bytes = [0; N];
    bytes.copy_from_slice(split(from, N)?);
    Ok(bytes)
}
impl Cells {
    fn decode(self, from: &mut &[u8], sh: &CSiftStarShape, row: &mut CSiftStarRow) -> Result<(), SiftError> {
        let (null, len, str_p, ival) = match self {
            Self::Key => (&mut row.key_null[..], &mut row.key_len[..], &mut row.key_p[..], &mut row.key_i[..]),
            Self::Payload => (&mut row.pay_null[..], &mut row.pay_len[..], &mut row.pay_p[..], &mut row.pay_i[..]),
        };
        for (i, &cls) in self.classes(sh).iter().enumerate() {
            null[i] = split_array::<1>(from)? != [0];
            if null[i] {
                continue;
            }
            if cls == SSC_STR {
                len[i] = u32::from_ne_bytes(split_array(from)?);
                str_p[i] = split(from, len[i] as usize)?.as_ptr().cast();
            } else {
                ival[i] = i64::from_ne_bytes(split_array(from)?);
            }
        }
        Ok(())
    }
}
/// The strings of the row point into `from`.
pub(crate) fn decode_row(mut from: &[u8], sh: &CSiftStarShape, row: &mut CSiftStarRow) -> Result<(), SiftError> {
    *row = FromZeros::new_zeroed();
    Cells::Key.decode(&mut from, sh, row)?;
    if star_period(sh.mode) {
        [row.lo_null, row.hi_null] = split_array::<2>(&mut from)?.map(|null| null != 0);
        row.lo = i64::from_ne_bytes(split_array(&mut from)?);
        row.hi = i64::from_ne_bytes(split_array(&mut from)?);
    }
    Cells::Payload.decode(&mut from, sh, row)
}
fn row_too_long() -> SiftError {
    SiftError::limit("a row of a dimension of the star join does not fit one allocation", "")
}
impl StarRadix {
    pub fn has_parts(&self) -> bool {
        self.parts.is_some()
    }
    /// The rows with a NULL key, or `None` when there are none.
    pub fn nulls(&mut self) -> Option<&mut SpillPartitions> {
        self.nulls.as_mut()
    }
    pub fn put_null(&mut self, sh: &CSiftStarShape, row: &CSiftStarRow) -> Result<(), SiftError> {
        encode_row(&mut self.record, sh, row);
        let nulls = match &mut self.nulls {
            Some(nulls) => nulls,
            none => none.insert(SpillPartitions::new(2)?),
        };
        nulls.put(0, 0, &self.record)?;
        self.nnull += 1;
        Ok(())
    }
    pub fn put(&mut self, sh: &CSiftStarShape, row: &CSiftStarRow) -> Result<(), SiftError> {
        let mut record = core::mem::take(&mut self.record);
        encode_row(&mut record, sh, row);
        self.put_record(sh, row, &record)?;
        self.record = record;
        Ok(())
    }
    fn put_record(&mut self, sh: &CSiftStarShape, row: &CSiftStarRow, record: &[u8]) -> Result<(), SiftError> {
        let part = if self.nparts > 1 { sift_star_row_part(sh, row, self.nparts) } else { 0 };
        self.parts()?.put(part, 0, record)?;
        self.nrows += 1;
        self.bytes += record.len() as u64;
        Ok(())
    }
    fn parts(&mut self) -> Result<&mut SpillPartitions, SiftError> {
        self.parts.as_mut().ok_or_else(|| SiftError::invariant("star join: a dimension without partitions"))
    }
    fn begin(&mut self, nparts: u32) -> Result<Option<SpillPartitions>, SiftError> {
        self.nparts = nparts.max(1);
        (self.nrows, self.bytes) = (0, 0);
        Ok(self.parts.replace(SpillPartitions::new(self.nparts.max(2))?))
    }
    fn repartition(&mut self, sh: &CSiftStarShape, nparts: u32) -> Result<(), SiftError> {
        let Some(mut old) = self.begin(nparts)? else { return Ok(()) };
        let mut row = FromZeros::new_zeroed();
        for part in 0..old.nparts() {
            old.read(part)?;
            while let Some((_, record)) = old.next()? {
                decode_row(record, sh, &mut row)?;
                self.put_record(sh, &row, record)?;
            }
            old.drop_part(part);
        }
        Ok(())
    }
    /// Reads a partition into `dim`. Whether it fits, and whether a chunk leaves rows for the next pass.
    pub fn load(
        &mut self,
        part: u32,
        sh: &CSiftStarShape,
        dim: &mut CSiftStarDim,
        pass: RadixPass,
    ) -> Result<(bool, bool), SiftError> {
        let nnull = self.nnull;
        let parts = self.parts()?;
        if pass.from_start {
            parts.read(part)?;
        }
        let (mut fits, mut more, mut row) = (true, false, FromZeros::new_zeroed());
        unsafe {
            sift_star_dim_init(dim, sh);
            while fits && !more {
                let Some((_, record)) = parts.next()? else { break };
                decode_row(record, sh, &mut row)?;
                let added = if pass.in_keys { star_dim_add_key(dim, &row) } else { sift_star_dim_add(dim, &row) };
                if !added && pass.chunked {
                    if dim.nrows == 0 {
                        return Err(row_too_long());
                    }
                    parts.unread();
                    more = true;
                } else {
                    fits = added;
                }
            }
            if fits {
                sift_rs_star_dim_finish(dim)?;
            }
        }
        dim.nnull = nnull;
        Ok((fits, more))
    }
    /// Reads a partition into `dim`, after a split into more partitions when that makes it fit.
    pub fn load_split(
        &mut self,
        part: u32,
        sh: &CSiftStarShape,
        dim: &mut CSiftStarDim,
        max_parts: u32,
        can_repart: bool,
        nparts: &mut u32,
    ) -> Result<bool, SiftError> {
        let splits = can_repart && !star_period(sh.mode) && sh.nkeys > 0;
        if splits && *nparts < max_parts {
            let avg_str = if self.nrows > 0 { self.bytes as f64 / self.nrows as f64 } else { 0.0 };
            let est = |parts: u32| sift_star_table_est(sh, self.nrows as f64 / f64::from(parts), avg_str);
            let want = core::iter::successors(Some(*nparts), |&w| (w < max_parts).then_some(w << 1))
                .find(|&w| w >= max_parts || est(w) <= sh.budget as f64)
                .unwrap_or(max_parts);
            if want > *nparts {
                self.repartition(sh, want)?;
                *nparts = want;
            }
        }
        let whole = RadixPass { chunked: false, from_start: true, in_keys: false };
        while !self.load(part, sh, dim, whole)?.0 {
            if !(splits && *nparts < max_parts && sift_star_dim_splits(dim, *nparts * 2)) {
                return Ok(false);
            }
            sift_rs_star_dim_free_buffers(dim);
            *nparts *= 2;
            self.repartition(sh, *nparts)?;
        }
        Ok(true)
    }
    /// Takes the rows that `dim` has so far.
    pub fn spill(&mut self, dim: &CSiftStarDim, nparts: u32) -> Result<(), SiftError> {
        self.begin(nparts)?;
        let sh = &dim.shape;
        unsafe {
            let (dcap, arena) =
                (dim.dcap as usize, crate::guard::opt_slice(dim.arena.cast::<u8>(), dim.arena_used as usize));
            if dim.dense {
                for s in 0..dim.dcap {
                    if !star_dense_has(dim, u64::from(s)) {
                        continue;
                    }
                    let su = s as usize;
                    let mut row: CSiftStarRow = FromZeros::new_zeroed();
                    row.key_i[0] = dim.dbase.wrapping_add(i64::from(s));
                    for c in 0..(sh.npay as usize) {
                        let isnull = dim.rows().pay_null(c, su);
                        row.pay_null[c] = isnull;
                        if isnull {
                            continue;
                        }
                        if sh.pcls[c] == SSC_STR {
                            let off = crate::guard::opt_slice(dim.dpay[c].cast::<u64>(), dcap)[su] as usize;
                            row.pay_p[c] = arena[off..].as_ptr().cast();
                            row.pay_len[c] = crate::guard::opt_slice(dim.dlen[c], dcap)[su];
                        } else if sh.pcls[c] == SSC_F64 {
                            row.pay_i[c] = crate::guard::opt_slice(dim.dpay[c].cast::<i64>(), dcap)[su];
                        } else {
                            row.pay_i[c] = dim.rows().dense_bits(c, su) as i64;
                        }
                    }
                    self.put(sh, &row)?;
                }
                return Ok(());
            }
            let nrows = dim.nrows as usize;
            let load_slots = |base_col: usize,
                              n: usize,
                              idx: usize,
                              cls: &[u32],
                              nulls: &mut [bool],
                              ptrs: &mut [*const core::ffi::c_char],
                              lens: &mut [u32],
                              ints: &mut [i64]| {
                for j in 0..n {
                    let col = base_col + j;
                    nulls[j] = crate::guard::opt_slice(dim.null[col], nrows)[idx] != 0;
                    if nulls[j] {
                        continue;
                    }
                    let value = crate::guard::opt_slice(dim.col[col], nrows)[idx];
                    if cls[j] == SSC_STR {
                        ptrs[j] = arena[value as usize..].as_ptr().cast();
                        lens[j] = crate::guard::opt_slice(dim.len[col], nrows)[idx];
                    } else {
                        ints[j] = value as i64;
                    }
                }
            };
            let (los, his, pok) = (
                crate::guard::opt_slice(dim.lo, nrows),
                crate::guard::opt_slice(dim.hi, nrows),
                crate::guard::opt_slice(dim.period_ok, nrows),
            );
            for idx in 0..nrows {
                let mut row: CSiftStarRow = FromZeros::new_zeroed();
                load_slots(
                    0,
                    sh.nkeys as usize,
                    idx,
                    &sh.kcls,
                    &mut row.key_null,
                    &mut row.key_p,
                    &mut row.key_len,
                    &mut row.key_i,
                );
                if star_period(sh.mode) {
                    (row.lo, row.hi) = (los[idx], his[idx]);
                    (row.lo_null, row.hi_null) = (pok[idx] == 0, pok[idx] == 0);
                }
                load_slots(
                    sh.nkeys as usize,
                    sh.npay as usize,
                    idx,
                    &sh.pcls,
                    &mut row.pay_null,
                    &mut row.pay_p,
                    &mut row.pay_len,
                    &mut row.pay_i,
                );
                self.put(sh, &row)?;
            }
        }
        Ok(())
    }
}
