//! Dictionaries of the strings that the summaries of a part need, made while the part is read.
use super::dict::dict_enc;
use super::distinct::SiftDictEnc;
use super::part::sift_host_stat_add;
use crate::f2::preagg::common::SIFT_STAT_PREAGG_DICT_SORT_VALUES;
use crate::shared::CColIn;
use core::cell::Cell;
use core::ffi::c_char;
use core::ptr;
use sift_f2_preagg::image::{PreaggImageSet, strip_pg_varlena};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};

/// The strings of a column that readers of the unfinished dictionary can see.
#[derive(Clone, Debug, Default)]
struct Shown {
    starts: Vec<*const c_char>,
    lengths: Vec<u32>,
}

#[derive(Debug)]
struct ImageStrings {
    all: PreaggImageSet,
    shown: Vec<Shown>,
}

/// Dictionaries that grow with each granule. Their codes are in the order in which the strings came, until
/// [`finish`](Self::finish) sorts them.
#[derive(Debug)]
pub(crate) struct Images<'a> {
    cx: McxtRef<'a>,
    strings: &'a mut ImageStrings,
    unfinished: &'a [Cell<SiftDictEnc>],
}

impl<'a> Images<'a> {
    /// Puts an empty dictionary for each of `leaves` into `dicts`, which has a place for each column.
    pub(crate) fn begin(
        cx: McxtRef<'a>,
        leaves: impl Iterator<Item = usize>,
        dicts: &[Cell<*const SiftDictEnc>],
    ) -> Result<Self, SiftError> {
        let (leaves, ncols) = (leaves.collect::<Vec<_>>(), dicts.len());
        let empty =
            SiftDictEnc { n: 0, p: ptr::null_mut(), len: ptr::null_mut(), row_codes: ptr::null_mut(), nrows: 0 };
        let unfinished = &*Cell::from_mut(cx.alloc_slice(&vec![empty; ncols])?).as_slice_of_cells();
        for &leaf in &leaves {
            dicts[leaf].set(unfinished[leaf].as_ptr());
        }
        let strings = ImageStrings { all: PreaggImageSet::new(ncols, &leaves), shown: vec![Shown::default(); ncols] };
        Ok(Self { cx, strings: cx.hold(strings)?, unfinished })
    }

    /// The code of a string, or `None` if the dictionary would get too large.
    pub(crate) fn intern(&mut self, leaf: usize, string: &[u8]) -> Option<u32> {
        self.strings.all.intern(leaf, string)
    }

    /// Gives each row its code. Returns `false` if the dictionary would get too large.
    pub(crate) fn encode(&mut self, leaf: usize, rows: &StringRows<'_>, codes: &mut [u32]) -> Result<bool, SiftError> {
        Ok(rows.encode(codes, |string| self.intern(leaf, string)) && self.show(leaf)?)
    }

    fn show(&mut self, leaf: usize) -> Result<bool, SiftError> {
        let (ImageStrings { all, shown }, unfinished) = (&mut *self.strings, &self.unfinished[leaf]);
        let (Some(Some(strings)), shown) = (all.leaves.get(leaf), &mut shown[leaf]) else {
            return Ok(true);
        };
        let ends = &strings.offsets[shown.starts.len()..];
        if ends.len() < 2 {
            return Ok(true);
        }
        let first = ends[0] as usize;
        let bytes = &*self.cx.alloc_slice(&strings.bytes[first..])?;
        for end in ends.windows(2) {
            let string = &bytes[end[0] as usize - first..end[1] as usize - first];
            shown.starts.push(string.as_ptr().cast());
            shown.lengths.push(string.len() as u32);
        }
        let (n, p, len) = (shown.starts.len() as u32, shown.starts.as_mut_ptr(), shown.lengths.as_mut_ptr());
        unfinished.set(SiftDictEnc { n, p, len, ..unfinished.get() });
        Ok(true)
    }

    /// Puts the sorted dictionary of each of `leaves` into `dicts`, or null if it has no strings. Its `row_codes` map
    /// the codes that were given out.
    pub(crate) fn finish(
        self,
        leaves: impl Iterator<Item = usize>,
        dicts: &[Cell<*const SiftDictEnc>],
    ) -> Result<(), SiftError> {
        for leaf in leaves {
            let strings = self.strings.all.leaves.get(leaf).and_then(Option::as_ref);
            let Some(strings) = strings.filter(|strings| !strings.is_empty()) else {
                dicts[leaf].set(ptr::null());
                continue;
            };
            sift_host_stat_add(SIFT_STAT_PREAGG_DICT_SORT_VALUES, i64::from(strings.len()));
            let (bytes, ends, codes) = strings.into_sorted();
            let bytes = &*self.cx.alloc_slice(&bytes)?;
            let sorted: Vec<_> = ends.windows(2).map(|end| &bytes[end[0] as usize..end[1] as usize]).collect();
            dicts[leaf].set(dict_enc(self.cx, &sorted, &codes)?);
        }
        Ok(())
    }
}

/// The strings in some rows of a column.
#[derive(Debug)]
pub(crate) struct StringRows<'r> {
    len: usize,
    starts: &'r [*const c_char],
    lengths: &'r [u32],
    selected: Option<&'r [bool]>,
    nulls: Option<&'r [bool]>,
    tags: Option<&'r [u8]>,
    has_header: bool,
}

impl<'r> StringRows<'r> {
    /// # Safety
    /// The arrays of `column` and `selected` that are not null have an entry for each of `len` rows. A row that is
    /// selected, not null and has no tag has its string, behind a varlena header if `has_header` is set.
    pub(crate) unsafe fn new(column: &'r CColIn, len: usize, selected: *const bool, has_header: bool) -> Self {
        // SAFETY: the caller upholds the same contract.
        unsafe {
            Self {
                len,
                starts: opt_slice(column.s, len),
                lengths: opt_slice(column.slen, len),
                selected: (!selected.is_null()).then(|| opt_slice(selected, len)),
                nulls: (!column.isnull.is_null()).then(|| opt_slice(column.isnull, len)),
                tags: (!column.tag.is_null()).then(|| opt_slice(column.tag, len)),
                has_header,
            }
        }
    }

    pub(crate) const fn len(&self) -> usize {
        self.len
    }

    /// Gives each row that has a string its code. Returns `false` at the first string without one.
    pub(crate) fn encode(&self, codes: &mut [u32], mut code_of: impl FnMut(&[u8]) -> Option<u32>) -> bool {
        codes[..self.len].iter_mut().enumerate().all(|(row, code)| {
            let is_out = self.selected.is_some_and(|selected| !selected[row])
                || self.tags.is_some_and(|tags| tags[row] != 0)
                || self.nulls.is_some_and(|nulls| nulls[row]);
            if is_out {
                return true;
            }
            // SAFETY: the row has its string, as `new` was promised.
            let string = unsafe { opt_slice(self.starts[row].cast::<u8>(), self.lengths[row] as usize) };
            code_of(strip_pg_varlena(string, self.has_header)).inspect(|&found| *code = found).is_some()
        })
    }
}
