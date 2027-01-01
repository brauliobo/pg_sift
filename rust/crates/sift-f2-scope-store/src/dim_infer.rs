//! Picks the cube dimensions of a scope summary from the parts of a relation.

use crate::dims_slot_ent_exec::{DimColMeta, DimInferAction, classify_dim_candidate};
use crate::slot_dims::{DIM_MAX_CARD, IntDimCardTracker, SCOPE_DIM_GROUPS};

const ARR_FLAG_SAMPLE_GRANULES: u32 = 8;

#[derive(Copy, Clone, Debug, Default)]
pub struct IntStats {
    pub nrows: u64,
    pub nnull: u64,
    /// `(min, max)` of the leaf when every part has a range for it.
    pub range: Option<(i64, i64)>,
    pub nsamples: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum DimPart {
    /// Already covered by the stored summary.
    Skip,
    /// The part has no column for the leaf.
    Unreadable,
    /// The part's own dictionary of `len` strings holds every value.
    Dictionary {
        len: u32,
    },
    Granules {
        len: u32,
    },
}

/// Distinct strings gathered for one leaf; `false` means the leaf does not fit.
pub trait DimStrSink {
    type Error;

    fn max_items(&self) -> u32;
    fn len(&self) -> u32;
    fn add(&mut self, s: &[u8], allow_overflow: bool) -> Result<bool, Self::Error>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

use std::collections::HashMap;

#[derive(Debug)]
pub struct DimStrings {
    entries: HashMap<Vec<u8>, (usize, u64)>,
    bytes: usize,
    max_bytes: usize,
    max_items: u32,
}
impl DimStrings {
    pub fn new(max_items: u32, max_bytes: usize) -> Self {
        Self { entries: HashMap::new(), bytes: 0, max_bytes, max_items }
    }
    pub fn take(&mut self) -> Vec<(Vec<u8>, u64)> {
        self.bytes = 0;
        let mut items = vec![(Vec::new(), 0); self.entries.len()];
        for (key, (index, count)) in core::mem::take(&mut self.entries) {
            items[index] = (key, count);
        }
        items
    }
}
impl DimStrSink for DimStrings {
    type Error = sift_host::SiftError;
    fn max_items(&self) -> u32 {
        self.max_items
    }
    fn len(&self) -> u32 {
        self.entries.len() as u32
    }
    fn add(&mut self, s: &[u8], allow_overflow: bool) -> Result<bool, sift_host::SiftError> {
        if s.len() > crate::ctree_flip_exec::SIFT_F2S_DIM_STR_MAX {
            return Ok(allow_overflow);
        }
        if let Some((_, count)) = self.entries.get_mut(s) {
            *count += 1;
            return Ok(true);
        }
        let bytes = self.bytes + s.len() + 1;
        if self.len() >= self.max_items
            || self.max_bytes > 0 && bytes > self.max_bytes
            || core::str::from_utf8(s).is_err()
        {
            return Ok(allow_overflow);
        }
        self.entries.insert(s.to_vec(), (self.entries.len(), 1));
        self.bytes = bytes;
        Ok(true)
    }
}

pub trait DimStrRows<S: DimStrSink> {
    fn nparts(&self) -> u32;
    fn open_part(&mut self, part: u32, leaf: u32, is_child: bool) -> Result<DimPart, S::Error>;
    /// Adds the dictionary of the open part.
    fn add_dictionary(&mut self, sink: &mut S) -> Result<bool, S::Error>;
    /// Adds string `code` of the dictionary the stored summary already has.
    fn add_stored(&mut self, code: u32, sink: &mut S) -> Result<bool, S::Error>;
    /// Adds the non-null strings of one granule of the open part.
    fn add_granule(&mut self, granule: u32, allow_overflow: bool, sink: &mut S) -> Result<bool, S::Error>;
}

/// Gathers the distinct strings of `leaf`; an array element leaf is sampled.
pub fn scan_str_dim<S: DimStrSink, R: DimStrRows<S>>(
    rows: &mut R,
    sink: &mut S,
    leaf: u32,
    is_child: bool,
) -> Result<bool, S::Error> {
    let mut sampled = 0;
    for part in 0..rows.nparts() {
        match rows.open_part(part, leaf, is_child)? {
            DimPart::Skip => {}
            DimPart::Unreadable => return Ok(false),
            DimPart::Dictionary { len } => {
                if len > sink.max_items() || !rows.add_dictionary(sink)? {
                    return Ok(false);
                }
            }
            DimPart::Granules { len } => {
                for granule in 0..len {
                    if is_child && sampled >= ARR_FLAG_SAMPLE_GRANULES {
                        break;
                    }
                    if !rows.add_granule(granule, is_child, sink)? {
                        return Ok(false);
                    }
                    sampled += 1;
                }
            }
        }
    }
    Ok(!is_child || !sink.is_empty())
}

/// Extends the stored dictionary of `stored` strings with those of `leaves`. The
/// stored codes must keep their positions.
pub fn append_dim_dicts<S: DimStrSink, R: DimStrRows<S>>(
    rows: &mut R,
    sink: &mut S,
    leaves: &[u32],
    stored: u32,
) -> Result<bool, S::Error> {
    for code in 0..stored {
        if !rows.add_stored(code, sink)? || sink.len() != code + 1 {
            return Ok(false);
        }
    }
    for &leaf in leaves {
        if !scan_str_dim(rows, sink, leaf, false)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// The strings and candidate output of dimension inference.
pub trait DimInferHost {
    type Error;
    type Vec: DimStrSink<Error = Self::Error>;

    fn int_stats(&mut self, leaf: u32) -> Result<IntStats, Self::Error>;
    /// Appends the non-null values of sample `sample`; `false` when unreadable.
    fn int_sample(&mut self, sample: u32, leaf: u32, out: &mut Vec<i64>) -> Result<bool, Self::Error>;
    fn new_vec(&mut self, max_items: u32, budgeted: bool) -> Self::Vec;
    fn collect(&mut self, leaf: u32, is_child: bool, vec: &mut Self::Vec) -> Result<bool, Self::Error>;
    fn emit_int(&mut self, leaf: u32, card: u32, wide_dict: bool);
    fn emit_key_exists(&mut self, leaf: u32);
    fn emit_dict(&mut self, leaf: u32, vec: &mut Self::Vec, wide_dict: bool) -> Result<(), Self::Error>;
    fn emit_arr_flags(&mut self, leaf: u32, vec: &mut Self::Vec);
}

/// Number of cube cells of an integer leaf, or `None` when it has too many.
pub fn int_dim_card<H: DimInferHost>(host: &mut H, leaf: u32, allow_wide: bool) -> Result<Option<u32>, H::Error> {
    let stats = host.int_stats(leaf)?;
    let limit = if allow_wide { SCOPE_DIM_GROUPS } else { DIM_MAX_CARD };
    if stats.nnull == stats.nrows {
        return Ok(allow_wide.then_some(1));
    }
    if let Some((min, max)) = stats.range {
        let width = (max as u64).wrapping_sub(min as u64);
        if width < u64::from(limit) {
            return Ok(Some(width as u32 + 1 + u32::from(stats.nnull > 0)));
        }
    }
    let mut vals = Vec::new();
    for sample in 0..stats.nsamples {
        if !host.int_sample(sample, leaf, &mut vals)? {
            return Ok(None);
        }
    }
    let mut tracker = IntDimCardTracker::new(allow_wide);
    if !vals.iter().all(|&v| tracker.add(v)) {
        return Ok(None);
    }
    Ok(tracker.finish(allow_wide, vals.len() as u64, stats.nnull))
}

#[derive(Copy, Clone, Debug)]
pub struct DimInferInput<'a> {
    pub cols: &'a [DimColMeta],
    /// The `dims = '...'` leaves, or `None` to look at every column.
    pub explicit: Option<&'a [i32]>,
    pub is_table: bool,
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub dual_excl_leaf: i32,
    /// Capacity of the candidate list.
    pub max_candidates: usize,
}

struct Emitter<'a, H> {
    host: &'a mut H,
    room: usize,
}

impl<H: DimInferHost> Emitter<'_, H> {
    /// Takes one candidate slot and fills it, if any is left.
    fn emit<T: Default>(&mut self, fill: impl FnOnce(&mut H) -> T) -> T {
        if self.room == 0 {
            return T::default();
        }
        self.room -= 1;
        fill(self.host)
    }

    fn key_exists(&mut self, leaf: u32) {
        self.emit(|host| host.emit_key_exists(leaf));
    }

    /// Emits a dictionary or key presence candidate; `true` if presence is still to be added.
    fn text(&mut self, leaf: u32, explicit: bool, exact: bool, sel_kex: bool, is_jkey: bool) -> Result<bool, H::Error> {
        let max = if explicit { SCOPE_DIM_GROUPS } else { DIM_MAX_CARD };
        let mut vec = self.host.new_vec(max, true);
        let usable = exact
            && self.host.collect(leaf, false, &mut vec)?
            && (!vec.is_empty() || explicit)
            && (!is_jkey || vec.len() >= 2 || !sel_kex);
        if !usable {
            if sel_kex {
                self.key_exists(leaf);
            }
            return Ok(false);
        }
        let wide = vec.len() > DIM_MAX_CARD;
        self.emit(|host| host.emit_dict(leaf, &mut vec, wide).err()).map_or(Ok(sel_kex), Err)
    }
}

/// Emits the dimension candidates of the columns, in column (or `dims`) order.
pub fn infer_dim_candidates<H: DimInferHost>(host: &mut H, input: &DimInferInput<'_>) -> Result<(), H::Error> {
    let explicit = input.explicit.is_some();
    let ncols = input.cols.len() as u32;
    let count = input.explicit.map_or(ncols as usize, <[i32]>::len);
    let mut out = Emitter { host, room: input.max_candidates };
    let mut deferred_kex = Vec::new();
    for dno in 0..count {
        if out.room == 0 {
            break;
        }
        let leaf = input.explicit.map_or(dno as u32, |d| d[dno] as u32);
        let action = classify_dim_candidate(
            input.cols,
            leaf as usize,
            explicit,
            input.is_table,
            input.member_leaf,
            input.time_leaf,
            input.dual_excl_leaf,
        );
        match action {
            DimInferAction::Skip => {}
            DimInferAction::EmitBoolInt => out.emit(|host| host.emit_int(leaf, 3, false)),
            DimInferAction::SampleInt => {
                if let Some(card) = int_dim_card(out.host, leaf, explicit)? {
                    out.emit(|host| host.emit_int(leaf, card, card > DIM_MAX_CARD));
                }
            }
            DimInferAction::CollectText { exact, sel_kex, is_jkey } => {
                if out.text(leaf, explicit, exact, sel_kex, is_jkey)? {
                    deferred_kex.push(leaf);
                }
            }
            DimInferAction::EmitKeyExists => out.key_exists(leaf),
            DimInferAction::CollectArrFlags => {
                let mut vec = out.host.new_vec(DIM_MAX_CARD, false);
                if out.host.collect(leaf, true, &mut vec)? {
                    out.emit(|host| host.emit_arr_flags(leaf, &mut vec));
                }
            }
        }
    }
    deferred_kex.into_iter().for_each(|leaf| out.key_exists(leaf));
    Ok(())
}
