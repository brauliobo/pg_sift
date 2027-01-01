//! What a reader stores about a unit, as slices that live as long as the unit is open, and the group table that takes it.
use crate::abi::src::SiftVecC;
use crate::abi::ws::{SiftSrcDictC, SiftSrcHistC, SiftSrcRollupC, SiftSrcRollupNeedC, SiftSrcUnitC, SiftStrViewC};
use crate::execution_kernels::agg_abi::CSiftAggScanStats;
use crate::pg::mcxt::host_mcxt_reset;
use crate::store_run::F1Reader;
use core::ffi::c_int;
use core::marker::PhantomData;
use core::ptr::{self, NonNull};
use sift_abi::HostMemCtx;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_I64, SVEC_STRVIEW};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRef;

/// The texts behind the codes of a column.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Dict<'a> {
    offsets: &'a [u32],
    bytes: &'a [u8],
    raw: SiftSrcDictC,
}
impl<'a> Dict<'a> {
    unsafe fn of(raw: Option<&SiftSrcDictC>) -> Option<Self> {
        unsafe {
            let raw = *raw?;
            let offsets = opt_slice(raw.off, raw.n as usize + 1);
            let bytes = opt_slice(raw.bytes.cast::<u8>(), offsets.last().map_or(0, |&end| end as usize));
            Some(Self { offsets, bytes, raw })
        }
    }
    pub(crate) fn text(&self, code: i64) -> &'a [u8] {
        let code = code as usize;
        &self.bytes[self.offsets[code] as usize..self.offsets[code + 1] as usize]
    }
    pub(crate) const fn raw(&self) -> &SiftSrcDictC {
        &self.raw
    }
}

/// The sums and extremes of one column, a value for each group.
#[derive(Copy, Clone, Debug)]
pub(crate) struct Measure<'a> {
    pub(crate) leaf: c_int,
    pub(crate) nn: &'a [u32],
    pub(crate) sum: Option<&'a [[u8; 16]]>,
    pub(crate) sumf: Option<&'a [f64]>,
    pub(crate) min: Option<&'a [i64]>,
    pub(crate) max: Option<&'a [i64]>,
    pub(crate) minf: Option<&'a [f64]>,
    pub(crate) maxf: Option<&'a [f64]>,
}
impl Measure<'_> {
    pub(crate) fn sum_at(&self, group: usize) -> i128 {
        self.sum.map_or(0, |sums| i128::from_ne_bytes(sums[group]))
    }
}

/// The groups that a unit stores for one column.
#[derive(Debug)]
pub(crate) struct Groups<'a> {
    pub(crate) has_null: bool,
    pub(crate) grain: c_int,
    pub(crate) count: &'a [u32],
    pub(crate) key: &'a [i64],
    pub(crate) dict: Option<Dict<'a>>,
    pub(crate) measures: Vec<Measure<'a>>,
}
#[derive(Copy, Clone, Debug)]
pub(crate) enum Value<'a> {
    Int(i64),
    Text(&'a [u8]),
}
impl<'a> Groups<'a> {
    unsafe fn of(h: &SiftSrcHistC) -> Self {
        let n = h.ngroups as usize;
        unsafe {
            let measures = (0..h.nmeas.max(0) as usize).map(|m| Measure {
                leaf: h.meas[m],
                nn: opt_slice(h.nn[m], n),
                sum: NonNull::new(h.sum[m].cast_mut().cast()).map(|p| opt_slice(p.as_ptr(), n)),
                sumf: NonNull::new(h.sumf[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                min: NonNull::new(h.min[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                max: NonNull::new(h.max[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                minf: None,
                maxf: None,
            });
            Self {
                has_null: h.has_null,
                grain: h.grain,
                count: opt_slice(h.count, n),
                key: opt_slice(h.key, n),
                dict: Dict::of(h.dict.as_ref()),
                measures: measures.collect(),
            }
        }
    }
    pub(crate) const fn is_null(&self, group: usize) -> bool {
        self.has_null && group + 1 == self.count.len()
    }
    pub(crate) fn value(&self, group: usize) -> Value<'a> {
        let key = self.key[group];
        self.dict.as_ref().map_or(Value::Int(key), |dict| Value::Text(dict.text(key)))
    }
}

/// One of the columns that a rollup groups by.
#[derive(Debug)]
pub(crate) struct GroupDim<'a> {
    pub(crate) leaf: c_int,
    key: &'a [i64],
    isnull: Option<&'a [u8]>,
    pub(crate) dict: Option<Dict<'a>>,
}
impl<'a> GroupDim<'a> {
    pub(crate) fn code(&self, tuple: usize) -> Option<i64> {
        (!self.isnull.is_some_and(|nulls| nulls[tuple] != 0)).then(|| self.key[tuple])
    }
    /// The values of this column alone, as the groups that a predicate tests.
    pub(crate) fn groups(&self) -> Groups<'a> {
        Groups { has_null: false, grain: 0, count: &[], key: self.key, dict: self.dict, measures: Vec::new() }
    }
}

/// The groups that a unit stores for several columns together.
#[derive(Debug)]
pub(crate) struct Rollup<'a> {
    pub(crate) count: &'a [u32],
    pub(crate) dims: Vec<GroupDim<'a>>,
    pub(crate) measures: Vec<Measure<'a>>,
}
impl<'a> Rollup<'a> {
    unsafe fn of(r: &SiftSrcRollupC) -> Self {
        let n = r.ntuples as usize;
        unsafe {
            let dims = (0..r.ndims.max(0) as usize).map(|j| GroupDim {
                leaf: r.dim[j],
                key: opt_slice(r.key[j], n),
                isnull: NonNull::new(r.isnull[j].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                dict: Dict::of(r.dict[j].as_ref()),
            });
            let measures = (0..r.nmeas.max(0) as usize).map(|m| Measure {
                leaf: r.meas[m],
                nn: opt_slice(r.nn[m], n),
                sum: NonNull::new(r.sum[m].cast_mut().cast()).map(|p| opt_slice(p.as_ptr(), n)),
                sumf: NonNull::new(r.sumf[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                min: NonNull::new(r.min[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                max: NonNull::new(r.max[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                minf: NonNull::new(r.minf[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
                maxf: NonNull::new(r.maxf[m].cast_mut()).map(|p| opt_slice(p.as_ptr(), n)),
            });
            Self { count: opt_slice(r.count, n), dims: dims.collect(), measures: measures.collect() }
        }
    }
    /// The counts and measures without a key: a fold takes its keys from the dimensions.
    pub(crate) fn groups(&self) -> Groups<'a> {
        Groups { has_null: false, grain: 0, count: self.count, key: &[], dict: None, measures: self.measures.clone() }
    }
}

/// The values that occur in a column: a list, or a bitmap from `first_word` on.
#[derive(Debug)]
pub(crate) struct Presence<'a> {
    pub(crate) keys: &'a [i64],
    pub(crate) first_word: i64,
    pub(crate) words: &'a [u8],
}

/// A stored segment, to tell it from others.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct SegmentId {
    pub(super) locator: (u32, u32),
    pub(super) generation: u64,
}

/// An open unit with the reader and the source it comes from.
#[derive(Copy, Clone, Debug)]
pub(crate) struct UnitReader<'a> {
    pub(crate) reader: F1Reader,
    pub(crate) source: Option<PgRef<'a, u8>>,
    pub(crate) unit: SiftSrcUnitC,
}
impl<'a> UnitReader<'a> {
    /// # Safety
    /// `reader` reads `source`, `unit` is open in it for `'a`, and what the reader returns stays in the memory of the unit until then.
    pub(crate) const unsafe fn new(reader: F1Reader, source: Option<PgRef<'a, u8>>, unit: &'a SiftSrcUnitC) -> Self {
        Self { reader, source, unit: *unit }
    }
    pub(crate) const fn nrow(&self) -> c_int {
        self.unit.nrow
    }
    /// The number of stored summaries that the unit stands for, 0 for one unit of rows.
    pub(crate) const fn summaries(&self) -> u32 {
        self.unit.nsu
    }
    /// The same unit with only its live rows counted.
    pub(crate) const fn with_rows(mut self, nrow: c_int) -> Self {
        self.unit.nrow = nrow;
        self
    }
    pub(crate) fn groups(&self, leaf: c_int, need: &SiftSrcRollupNeedC) -> Result<Option<Groups<'a>>, SiftError> {
        Ok(self.histogram(leaf, Some(need))?.map(|h| unsafe { Groups::of(&h) }))
    }
    pub(crate) fn rollup(
        &self,
        list: c_int,
        need: Option<&SiftSrcRollupNeedC>,
    ) -> Result<Option<Rollup<'a>>, SiftError> {
        Ok(self.rollup_record(list, need)?.map(|r| unsafe { Rollup::of(&r) }))
    }
    pub(crate) fn presence(&self, leaf: c_int) -> Result<Option<Presence<'a>>, SiftError> {
        Ok(self.presence_record(leaf)?.map(|p| unsafe {
            Presence {
                keys: opt_slice(p.keys, p.nkeys as usize),
                first_word: p.wbase,
                words: opt_slice(p.words, p.nwords as usize * 8),
            }
        }))
    }
    pub(crate) fn segment_groups(&self, leaf: c_int) -> Result<Option<Groups<'a>>, SiftError> {
        Ok(self.histogram(leaf, None)?.map(|h| unsafe { Groups::of(&h) }))
    }
}

/// A memory context for one unit at a time. Its parent frees it.
#[derive(Debug)]
pub(crate) struct Scratch(NonNull<HostMemCtx>);
impl Scratch {
    /// # Safety
    /// `parent` is a live context that outlives the value.
    pub(crate) unsafe fn new(parent: Option<&HostMemCtx>, name: &'static core::ffi::CStr) -> Result<Self, SiftError> {
        let cx = crate::common::allocset_create(parent, name)?;
        let scratch = Self(NonNull::from(cx.mcxt()));
        cx.into_raw();
        Ok(scratch)
    }
    pub(crate) fn reset(&mut self) -> Result<(), SiftError> {
        unsafe { host_mcxt_reset(self.0.as_ptr()) }
    }
    pub(crate) fn context(&self) -> &HostMemCtx {
        unsafe { self.0.as_ref() }
    }
}

/// The scan counters of an aggregate.
#[derive(Copy, Clone, Debug)]
pub(crate) struct ScanStats(NonNull<CSiftAggScanStats>);
impl ScanStats {
    /// # Safety
    /// `stats` points to counters that outlive the value and that nobody else holds a reference to during `add`.
    pub(crate) unsafe fn new(stats: &mut CSiftAggScanStats) -> Self {
        Self(NonNull::from(stats))
    }
    pub(crate) fn add(self, count: impl FnOnce(&mut CSiftAggScanStats)) {
        count(unsafe { &mut *self.0.as_ptr() });
    }
}

/// The group table of an aggregate.
#[derive(Copy, Clone, Debug)]
pub(crate) struct GroupTable(Option<NonNull<sift_abi::handles::SiftAggGroup>>);
impl GroupTable {
    /// # Safety
    /// `group` is the group table of an aggregate and outlives every use of the value.
    pub(crate) unsafe fn new(group: Option<&sift_abi::handles::SiftAggGroup>) -> Self {
        Self(group.map(NonNull::from))
    }
    pub(crate) fn handle(&self) -> Option<&sift_abi::handles::SiftAggGroup> {
        self.0.map(|p| unsafe { p.as_ref() })
    }
}

/// A column of a batch for the group table.
#[derive(Debug)]
pub(crate) struct VectorColumn<'a> {
    pub(crate) vector: SiftVecC,
    values: PhantomData<&'a mut [u8]>,
}
impl VectorColumn<'_> {
    /// # Safety
    /// The pointers of `vector` hold its values as long as the column lives.
    pub(crate) const unsafe fn new(vector: SiftVecC) -> Self {
        Self { vector, values: PhantomData }
    }
}

/// The values of a batch: integers or texts. The texts are borrowed from the unit they come from and merged before it closes.
#[derive(Debug)]
pub(crate) struct VectorBatch {
    text: bool,
    ints: Vec<i64>,
    texts: Vec<SiftStrViewC>,
    valid: [u64; SIFT_VEC_WORDS + 1],
}
impl VectorBatch {
    pub(crate) const fn new() -> Self {
        Self { text: false, ints: Vec::new(), texts: Vec::new(), valid: [0; SIFT_VEC_WORDS + 1] }
    }
    /// An empty batch of this type.
    pub(crate) fn start(&mut self, text: bool) {
        self.text = text;
        self.clear();
        if text {
            self.texts.resize(SIFT_VEC_LEN + 4, SiftStrViewC::default());
        } else {
            self.ints.resize(SIFT_VEC_LEN + 4, 0);
        }
    }
    pub(crate) fn clear(&mut self) {
        self.valid.fill(0);
    }
    pub(crate) fn put(&mut self, row: usize, value: Option<Value<'_>>) {
        self.valid[row >> 6] |= u64::from(value.is_some()) << (row & 63);
        match (self.text, value) {
            (false, Some(Value::Int(value))) => self.ints[row] = value,
            (false, _) => self.ints[row] = 0,
            (true, Some(Value::Text(text))) => {
                self.texts[row] = SiftStrViewC::make(text);
            }
            (true, _) => self.texts[row] = SiftStrViewC::default(),
        }
    }
    /// The slot of a text, for a value that is copied into another context.
    pub(crate) fn text_slot(&mut self, row: usize) -> &mut SiftStrViewC {
        self.valid[row >> 6] |= 1 << (row & 63);
        &mut self.texts[row]
    }
    pub(crate) fn put_ints(&mut self, values: &[i64]) {
        self.ints[..values.len()].copy_from_slice(values);
    }
    pub(crate) fn column(&mut self, n: usize, all_valid: bool) -> VectorColumn<'_> {
        let (data, kind) = if self.text {
            (self.texts.as_mut_ptr().cast(), SVEC_STRVIEW)
        } else {
            (self.ints.as_mut_ptr().cast(), SVEC_I64)
        };
        let valid = if all_valid { ptr::null_mut() } else { self.valid.as_mut_ptr() };
        let vector = SiftVecC {
            data,
            valid,
            len: n as u16,
            all_valid,
            dense: true,
            r#type: kind as c_int,
            ..SiftVecC::default()
        };
        unsafe { VectorColumn::new(vector) }
    }
}
