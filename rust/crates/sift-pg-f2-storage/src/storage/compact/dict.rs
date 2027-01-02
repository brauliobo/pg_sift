pub use crate::f2::storage::abi::base::CDictEnc;
use crate::f2::storage::abi::base::{PG_MAX_ALLOC_SIZE, SIFT_CELL_INT, SIFT_CELL_STR};
use crate::f2::storage::abi::structs::{CSiftColIn, CSiftPartSpec, CSiftRowBuf};
use crate::f2::storage::build::compact_hooks::sift_compact_open_input;
use crate::f2::storage::build::delta_hooks::sift_f2d_rowbuf_values;
use crate::f2::storage::build::pruning_hooks::sift_f2d_part_dict_max;
use crate::f2::storage::common::corrupt_err;
use crate::f2::storage::compact::exec::CSiftCompactResult;
use crate::f2::storage::granule::part::read::{StrDict, part_str_dict};
use crate::guard::opt_slice;
use core::ffi::{c_char, c_int};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::HostRel;
use sift_f2_compact::dict::{CodeMap, SourceCodeMaps, StringDict, merge_dicts};
use sift_host::SiftError;
#[unsafe(no_mangle)]
pub static sift_compact_dict_remap: AtomicBool = AtomicBool::new(true);

/// The string columns that a compaction rewrites as codes of one dictionary, merged from those of its source parts.
#[derive(Debug, Default)]
pub(crate) struct DictMerge {
    /// `SIFT_CELL_*` of each column while the rows are codes: a merged column holds integers.
    kinds: Vec<i32>,
    dicts: Vec<Option<StringDict>>,
    maps: SourceCodeMaps,
}

/// What a string column of the written part points to.
#[derive(Debug)]
pub(crate) struct ColumnStrings {
    strings: Vec<Option<ptr::NonNull<c_char>>>,
    lens: Vec<u32>,
    coded: Option<CodedStrings>,
}

/// Codes of the values, and their dictionary: one record over `strings` and `lens`.
#[derive(Debug)]
struct CodedStrings {
    codes: Vec<u32>,
    dict: Vec<CDictEnc>,
    nvalues: u32,
}

impl DictMerge {
    /// Merges the dictionaries of each string column that is no sort column and not in `keep_strings`, while every part
    /// has one and they fit `max_bytes`.
    pub(crate) fn plan(
        rel: &HostRel,
        part_id: u32,
        parts: &crate::storage::compact::job::Inputs<'_>,
        spec: &CSiftPartSpec,
        keep: &[bool],
        max_bytes: usize,
    ) -> Result<Self, SiftError> {
        let (nparts, ncols) = (parts.len(), spec.ncols as usize);
        // SAFETY: the caller passes a spec of `ncols` columns, and `keep_strings` null or with one flag for each.
        let (kinds, sort_cols) = {
            use crate::storage::compact::runner::pg_try::PartSpecExt;
            (spec.kinds_slice(), spec.sort_cols_slice())
        };
        let remap_on = sift_compact_dict_remap.load(Ordering::Relaxed) && nparts > 0;
        let mut merge =
            Self { kinds: kinds.to_vec(), dicts: vec![None; ncols], maps: SourceCodeMaps::new(nparts, ncols) };
        let mut inputs: Vec<Option<Vec<StringDict>>> = (0..ncols)
            .map(|c| {
                let kept = keep.get(c).copied().unwrap_or(false) || sort_cols.contains(&(c as u16));
                (remap_on && !kept && kinds[c] == SIFT_CELL_STR as i32).then(Vec::new)
            })
            .collect();
        if inputs.iter().all(Option::is_none) {
            return Ok(merge);
        }
        let mut sizes = vec![0usize; ncols];
        for (k, desc) in parts.descs().enumerate() {
            let (part, _owned) = match parts.part(k) {
                Some(part) => (part, None),
                None => {
                    let (part, cx) = { sift_compact_open_input(rel, desc, part_id)? };
                    (part, Some(cx))
                }
            };
            let phys = parts.remap(k).map(|r| unsafe { opt_slice(r.phys, ncols) });
            let mut held = 0usize;
            for (c, slot) in inputs.iter_mut().enumerate() {
                let Some(dicts) = slot else { continue };
                let col = phys.map_or(c as c_int, |phys| c_int::from(phys[c]));
                let dict = if col < 0 { None } else { part_str_dict(rel, part, col)? };
                let Some(StrDict { offsets, bytes }) = dict else {
                    *slot = None;
                    continue;
                };
                let size = bytes.len() + 8 * offsets.len().saturating_sub(1);
                if sizes[c] + size > PG_MAX_ALLOC_SIZE || held + sizes[c] + size > max_bytes {
                    *slot = None;
                    continue;
                }
                let copy = StringDict::new(offsets.to_vec(), bytes.to_vec())
                    .ok_or_else(|| corrupt_err("The offsets of a dictionary are not in ascending order."))?;
                sizes[c] += size;
                held += sizes[c];
                dicts.push(copy);
            }
        }
        for (c, dicts) in inputs.into_iter().enumerate() {
            let Some(dicts) = dicts else { continue };
            let (dict, maps) = merge_dicts(&dicts, sift_pg_base::pg::check_interrupts)?;
            maps.into_iter().enumerate().for_each(|(k, map)| merge.maps.set(k, c, map));
            merge.kinds[c] = SIFT_CELL_INT as i32;
            merge.dicts[c] = Some(dict);
        }
        Ok(merge)
    }

    /// `spec` for rows that hold codes; valid while `self` lives.
    pub(crate) fn spec(&self, spec: &CSiftPartSpec) -> CSiftPartSpec {
        CSiftPartSpec { kinds: self.kinds.as_ptr(), ..*spec }
    }

    /// The code maps of one source part, by column.
    pub(crate) fn source(&self, source: usize) -> &[Option<CodeMap>] {
        self.maps.source(source)
    }

    /// The dictionary of a column whose rows are codes; `None` also when no part has a string in it.
    pub(crate) fn coded(&self, col: usize) -> Option<&StringDict> {
        self.dicts[col].as_ref().filter(|d| !d.is_empty())
    }

    /// Gives the merged columns of `cols` their strings back: as codes of the strings that the rows use, or as plain
    /// strings where a dictionary does not pay. `cols` points into the result.
    pub(crate) fn finish(
        &self,
        rb: &CSiftRowBuf,
        cols: &mut [CSiftColIn],
        res: &mut CSiftCompactResult,
    ) -> Vec<(usize, ColumnStrings)> {
        let out: Vec<(usize, ColumnStrings)> = (0..self.dicts.len())
            .filter_map(|c| Some((c, self.coded(c)?)))
            .map(|(c, dict)| {
                // SAFETY: a merged column of the row buffer holds a code and a null flag for each of its values.
                let (codes, nulls) = unsafe {
                    let nvals = sift_f2d_rowbuf_values(rb, c as c_int) as usize;
                    (opt_slice((*rb.i.add(c)).cast_const(), nvals), opt_slice((*rb.isnull.add(c)).cast_const(), nvals))
                };
                (c, ColumnStrings::new(dict, codes, nulls))
            })
            .collect();
        for (c, strings) in &out {
            let col = &mut cols[*c];
            col.kind = SIFT_CELL_STR as i32;
            col.i = ptr::null();
            if let Some(coded) = &strings.coded {
                col.dcode = coded.codes.as_ptr();
                col.pdict = &raw const coded.dict[0];
                res.dict_cols_remapped += 1;
                res.dict_codes_remapped += u64::from(coded.nvalues);
            } else {
                col.s = strings.strings.as_ptr().cast();
                col.slen = strings.lens.as_ptr();
            }
        }
        out
    }
}

impl ColumnStrings {
    fn new(dict: &StringDict, codes: &[i64], nulls: &[bool]) -> Self {
        let mut used = vec![false; dict.len()];
        let mut nvalues = 0u32;
        for (&code, _) in codes.iter().zip(nulls).filter(|&(_, &null)| !null) {
            used[code as usize] = true;
            nvalues += 1;
        }
        let mut rank = vec![0u32; dict.len()];
        let mut nused = 0u32;
        for (rank, _) in rank.iter_mut().zip(&used).filter(|&(_, &used)| used) {
            *rank = nused;
            nused += 1;
        }
        if nused == 0 || nused > sift_f2d_part_dict_max(nvalues) {
            return Self::from_values(
                codes.iter().zip(nulls).map(|(&code, &null)| (!null).then(|| &dict[code as usize])),
            );
        }
        let mut column =
            Self::from_values(dict.iter().zip(&used).filter(|&(_, &used)| used).map(|(value, _)| Some(value)));
        let codes = codes.iter().zip(nulls).map(|(&code, &null)| if null { 0 } else { rank[code as usize] }).collect();
        let enc = CDictEnc {
            n: nused,
            _pad: 0,
            p: column.strings.as_ptr().cast(),
            len: column.lens.as_ptr(),
            row_codes: ptr::null(),
            _tail: ptr::null(),
        };
        column.coded = Some(CodedStrings { codes, dict: vec![enc], nvalues });
        column
    }

    fn from_values<'a>(values: impl Iterator<Item = Option<&'a [u8]>>) -> Self {
        let (strings, lens) = values
            .map(|value| match value {
                Some(bytes) => (Some(ptr::NonNull::from(bytes).cast()), bytes.len() as u32),
                None => (None, 0),
            })
            .unzip();
        Self { strings, lens, coded: None }
    }
}
