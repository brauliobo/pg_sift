//! A scan of a Format 1 relation that yields batches of rows with the elements of their stored arrays.
use crate::abi::pg_req::ERRCODE_FEATURE_NOT_SUPPORTED;
use crate::abi::src::{SiftAggInColC, SiftAggInputC};
use crate::abi::ws::{SiftAggBatchC, SiftAggGranCountsC, SiftF1ElemBatchC, SiftF1ElemSpecC, SiftF1RangeC, SiftF1ScanC};
use crate::common::host_out;
use crate::core::src_zone::SiftColPruneC;
use crate::engine::{
    JSON_LEAF_ATTR_BASE, SAGG_C_DATUM, SAGG_C_F64, SAGG_C_NONE, SAGG_C_TEXT, SIFT_AGG_SCALE_DATUM, SVEC_DATUM,
    SVEC_F64, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, sift_agg_col_input_attno, sift_agg_vatt_col, sift_agg_vatt_is_json,
};
use crate::host::sift_agg_class;
use crate::leaf::predicate_hooks::rd_layout_try;
use crate::root::pg_callbacks::pg_error;
use crate::store_run::batch::{sift_rs_f1_granules, sift_rs_f1_next};
use crate::store_run::elem::{elements_in_layout, sift_f1_source_elems};
use crate::store_run::open::{f1_source_open_impl, sift_rs_f1_close};
use crate::store_run::reader_for;
use core::ptr;
use core::ptr::NonNull;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::{BOOLOID, NUMERICOID};
use sift_abi::{HostRel, HostSnap};
use sift_host::SiftError;
use sift_pg_agg_exec::abi::agg::CSiftAggVexpr;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::{McxtOps, McxtRef};

use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

/// What an [`ElementScan`] reads. The pointers outlive the scan or are null.
#[derive(Debug)]
pub struct ElementScanSpec<'a> {
    pub input: &'a SiftAggInputC,
    pub quals: Option<&'a CSiftAggVexpr>,
    pub elems: &'a [SiftF1ElemSpecC],
    pub required: Option<&'a SiftColPruneC>,
    pub cells: Option<&'a sift_abi::handles::SiftF1UnitSink>,
    pub range: Option<&'a SiftF1RangeC>,
    pub tids: Option<(u64, u64)>,
}

/// A bit for each row of a batch.
pub type RowBits = [u64; SIFT_VEC_WORDS];

/// A batch of rows and, for each element spec of the scan, their elements.
#[derive(Debug)]
pub struct ElementBatch<'a> {
    pub rows: &'a SiftAggBatchC,
    elems: &'a [&'a SiftF1ElemBatchC],
    raises: &'a [Option<&'a RowBits>],
}

impl<'a> ElementBatch<'a> {
    /// The elements of the array `at`, and the rows whose array the scan could not read.
    pub fn elements(&self, at: usize) -> (&'a SiftF1ElemBatchC, &'a RowBits) {
        let elems = self.elems[at];
        // SAFETY: the source points `poison` to a full map, which lives as long as the batch.
        (elems, unsafe { &*elems.poison.cast() })
    }
    /// The rows with a value that raises an error when it is read.
    pub fn raised(&self) -> RowBits {
        let maps = self.raises.iter().flatten();
        maps.fold([0; SIFT_VEC_WORDS], |all, map| core::array::from_fn(|word| all[word] | map[word]))
    }
}

/// An open scan. PostgreSQL frees its memory on an error, [`ElementScan::close`] ends it on success.
#[derive(Debug)]
pub struct ElementScan {
    base: NonNull<sift_abi::handles::SiftAggSource>,
    batch: SiftAggBatchC,
    ncols: usize,
    nelems: usize,
}

impl ElementScan {
    /// # Safety
    /// `snap` and the pointers of `spec` are live until the scan is closed.
    pub fn open(snap: Option<&HostSnap>, spec: &ElementScanSpec<'_>) -> Result<Self, SiftError> {
        let mut scan: SiftF1ScanC = FromZeros::new_zeroed();
        scan.range = spec.range.map_or(ptr::null(), ptr::from_ref);
        scan.elem = spec.elems.as_ptr();
        scan.nelem = spec.elems.len() as i32;
        scan.cube = spec.cells.map_or(ptr::null(), |cells| ptr::from_ref(cells).cast());
        scan.elems = spec.required.map_or(ptr::null(), ptr::from_ref);
        scan.tid_range = spec.tids.is_some();
        (scan.tid_lo, scan.tid_hi) = spec.tids.unwrap_or_default();
        // SAFETY: the caller keeps what `scan` points to alive.
        let base = unsafe {
            f1_source_open_impl(
                McxtRef::from_raw(crate::pg::mcxt_current()),
                snap,
                spec.input,
                spec.quals,
                Some(&scan),
            )?
            .into_raw()
            .cast()
        };
        let ncols = spec.input.ncols.max(0) as usize;
        Ok(Self {
            base: NonNull::new(base).ok_or_else(|| SiftError::invariant("missing element scan source"))?,
            batch: FromZeros::new_zeroed(),
            ncols,
            nelems: spec.elems.len(),
        })
    }

    pub fn next(&mut self) -> Result<Option<ElementBatch<'_>>, SiftError> {
        // SAFETY: `base` is the open source of this scan.
        let more = host_out(false, |more, err| unsafe {
            let base = PgRef::from_non_null(self.base.cast());
            sift_rs_f1_next(base, &mut self.batch, &mut *more, &mut *err)
        })?;
        if !more {
            return Ok(None);
        }
        let raises = ptr::with_exposed_provenance(self.batch.pad_40 as usize);
        // SAFETY: the source keeps a batch, its raise maps and its elements until the next call.
        let (elems, raises) = unsafe {
            let elems = if self.nelems == 0 { ptr::null() } else { sift_f1_source_elems(self.base.as_ptr().cast()) };
            (opt_slice(elems.cast(), self.nelems), opt_slice(raises, self.ncols))
        };
        Ok(Some(ElementBatch { rows: &self.batch, elems, raises }))
    }

    pub fn units_read(&self) -> u64 {
        // SAFETY: `base` is the open source of this scan.
        unsafe { (*self.base.as_ptr().cast::<crate::abi::src::SiftF1SrcC<'_>>()).units_read }
    }

    pub fn close(self) -> Result<SiftAggGranCountsC, SiftError> {
        let mut counts = SiftAggGranCountsC::default();
        // SAFETY: `base` is the open source of this scan, which ends here.
        unsafe {
            sift_rs_f1_granules(&*self.base.as_ptr().cast(), &mut counts)?;
            let source = sift_pg_base::pg::PgBox::from_raw(self.base.as_ptr().cast())
                .ok_or_else(|| SiftError::invariant("an open element scan has a source"))?;
            sift_rs_f1_close(source)?;
        }
        Ok(counts)
    }
}

/// Whether the relation stores the elements that `spec` asks for.
pub fn elements_stored(rel: &HostRel, is_table: bool, spec: &SiftF1ElemSpecC) -> Result<bool, SiftError> {
    // SAFETY: the layout of an open relation lives as long as the relation.
    unsafe { Ok(elements_in_layout(&*rd_layout_try(reader_for(is_table), rel)?.as_ptr(), spec)) }
}

/// The input column that a Format 1 scan reads for `col`.
pub fn element_scan_column(col: &CSiftAggCol) -> Result<SiftAggInColC, SiftError> {
    let c = if sift_agg_vatt_is_json(col.attno) {
        sift_agg_vatt_col(col.attno, col.attno, col.typid, col.scale)
    } else {
        *col
    };
    // SAFETY: reads only the type identifier.
    let class = unsafe { sift_agg_class(c.typid) } as u32;
    let presence = c.jtype && c.typid == BOOLOID;
    let refused = (c.jtype && !presence) || (c.attno >= JSON_LEAF_ATTR_BASE && c.jleaf == 0);
    if refused || class == SAGG_C_DATUM || class == SAGG_C_NONE {
        pg_error(
            ERRCODE_FEATURE_NOT_SUPPORTED,
            &format!("the aggregate scan of an unnest over Format 1 reads no column of type {}", c.typid),
            None,
            Some(
                "Group by and aggregate integer, numeric, date, timestamp, float8 or text columns of the table that is unnested.",
            ),
        )?;
    }
    let attno = if presence {
        sift_agg_col_input_attno(&c)
    } else if c.jleaf > 0 {
        JSON_LEAF_ATTR_BASE + c.jleaf - 1
    } else {
        c.attno
    };
    let vector = match class {
        _ if c.scale == SIFT_AGG_SCALE_DATUM => SVEC_DATUM,
        _ if c.typid == NUMERICOID => SVEC_NUM64,
        SAGG_C_F64 => SVEC_F64,
        SAGG_C_TEXT => SVEC_STRVIEW,
        _ => SVEC_I64,
    };
    let mut input: SiftAggInColC = FromZeros::new_zeroed();
    input.attno = attno as i16;
    input.typid = c.typid;
    input.scale = c.scale as i16;
    input.r#type = vector as i32;
    Ok(input)
}
