use super::dict::part_dict_strings;
use super::merge::SidecarReader;
/// C-ABI mirror of `SiftStrCell` in `src/col/granule/granule.h` (16 bytes).
pub use crate::abi::sift_types::CSiftStrCell as SiftStrCellC;
use crate::guard::opt_slice;
use crate::host::part_buf_append;
use crate::shared::{SiftPartBuf, SiftPreaggCubeDesc};
use core::ffi::c_void;
use core::mem::size_of;
use sift_f2_preagg::delta_exec::{DeltaRowVals, SubtractReads, repatch_granule_cells, subtract_granule_cells};
use sift_f2_preagg::wire::{PreaggCell, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_DIST, SIFT_PREAGG_MAX_MEAS, WireLayout};
use sift_host::SiftError;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_storage::host::SiftPartDictC;
const _: () = assert!(size_of::<SiftStrCellC>() == 16);
/// C-ABI mirror of `SiftPreaggReads` in `src/col/f2/preagg/ffi.h` (48 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftPreaggReadsC {
    pub meas: u32,
    pub minmax: u32,
    pub float_sum: u32,
    pub dist: u32,
    pub per_fact: bool,
    pub sketches: bool,
    pub _pad0: [u8; 6],
    pub cell_dict: *const *const SiftPartDictC,
    pub prior_patch: *const c_void,
    pub peak_bytes: *mut usize,
}
const _: () = assert!(size_of::<SiftPreaggReadsC>() == 48);
impl From<&SiftPreaggReadsC> for SubtractReads {
    fn from(r: &SiftPreaggReadsC) -> Self {
        Self {
            meas: r.meas,
            minmax: r.minmax,
            float_sum: r.float_sum,
            dist: r.dist,
            per_fact: r.per_fact,
            sketches: r.sketches,
        }
    }
}
/// C-ABI mirror of `RowVals` passed from `src/col/f2/preagg/delta.c`.
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct SiftDeltaRowValsC {
    pub dim: [*const i64; SIFT_PREAGG_MAX_DIMS],
    pub dnull: [*const bool; SIFT_PREAGG_MAX_DIMS],
    pub dstr: [*const SiftStrCellC; SIFT_PREAGG_MAX_DIMS],
    pub dict: [*const SiftPartDictC; SIFT_PREAGG_MAX_DIMS],
    pub ival: [*const i64; SIFT_PREAGG_MAX_MEAS],
    pub fval: [*const f64; SIFT_PREAGG_MAX_MEAS],
    pub mnull: [*const bool; SIFT_PREAGG_MAX_MEAS],
    pub dist: [*const i64; SIFT_PREAGG_MAX_DIST],
    pub distnull: [*const bool; SIFT_PREAGG_MAX_DIST],
    pub enum_str: *const SiftStrCellC,
}
sift_pg_base::from_zeros!(SiftDeltaRowValsC);
unsafe fn str_cells_to_vec<'a>(ptr: *const SiftStrCellC, n: usize) -> Option<Vec<Option<&'a [u8]>>> {
    unsafe {
        if ptr.is_null() {
            return None;
        }
        let sl = opt_slice(ptr, n);
        let mut out = Vec::with_capacity(n);
        for sc in sl {
            if sc.isnull {
                out.push(None);
            } else {
                out.push(Some(opt_slice(sc.p.cast::<u8>(), sc.len as usize)));
            }
        }
        Some(out)
    }
}
fn build_row_vals<'a>(
    rv: &SiftDeltaRowValsC,
    nrows: usize,
    nerows: usize,
    edim: &[bool; SIFT_PREAGG_MAX_DIMS],
    emeas: &[bool; SIFT_PREAGG_MAX_MEAS],
    edist: [bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
) -> DeltaRowVals<'a> {
    unsafe {
        let mut dim_i64 = [None; SIFT_PREAGG_MAX_DIMS];
        let mut dim_null = [None; SIFT_PREAGG_MAX_DIMS];
        let mut dim_str: [Option<Vec<Option<&'a [u8]>>>; SIFT_PREAGG_MAX_DIMS] = core::array::from_fn(|_| None);
        let mut dict: [Option<Vec<&'a [u8]>>; SIFT_PREAGG_MAX_DIMS] = core::array::from_fn(|_| None);
        for d in 0..SIFT_PREAGG_MAX_DIMS {
            let n = if edim[d] { nerows } else { nrows };
            dim_i64[d] = (!rv.dim[d].is_null()).then(|| opt_slice(rv.dim[d], n));
            dim_null[d] = (!rv.dnull[d].is_null()).then(|| opt_slice(rv.dnull[d], n));
            dim_str[d] = str_cells_to_vec(rv.dstr[d], n);
            dict[d] = rv.dict[d].as_ref().map(|d| part_dict_strings(d));
        }
        let mut meas_i64 = [None; SIFT_PREAGG_MAX_MEAS];
        let mut meas_f64 = [None; SIFT_PREAGG_MAX_MEAS];
        let mut meas_null = [None; SIFT_PREAGG_MAX_MEAS];
        for m in 0..SIFT_PREAGG_MAX_MEAS {
            let n = if emeas[m] { nerows } else { nrows };
            meas_i64[m] = (!rv.ival[m].is_null()).then(|| opt_slice(rv.ival[m], n));
            meas_f64[m] = (!rv.fval[m].is_null()).then(|| opt_slice(rv.fval[m], n));
            meas_null[m] = (!rv.mnull[m].is_null()).then(|| opt_slice(rv.mnull[m], n));
        }
        let mut dist_i64 = [None; SIFT_PREAGG_MAX_DIST];
        let mut dist_null = [None; SIFT_PREAGG_MAX_DIST];
        for d in 0..SIFT_PREAGG_MAX_DIST {
            let n = if edist[d] { nerows } else { nrows };
            dist_i64[d] = (!rv.dist[d].is_null()).then(|| opt_slice(rv.dist[d], n));
            dist_null[d] = (!rv.distnull[d].is_null()).then(|| opt_slice(rv.distnull[d], n));
        }
        let en = if eenum { nerows } else { nrows };
        let enum_str = str_cells_to_vec(rv.enum_str, en);
        DeltaRowVals { dim_i64, dim_null, dim_str, dict, meas_i64, meas_f64, meas_null, dist_i64, dist_null, enum_str }
    }
}
fn decode_aos_cells(cd: &SiftPreaggCubeDesc, raw: &[u8]) -> Result<Vec<PreaggCell>, SiftError> {
    raw.chunks_exact(cd.cell_size()).map(|cell| PreaggCell::decode_aos(cd, WireLayout::LegacyRc8, cell)).collect()
}
fn encode_aos_cells(cd: &SiftPreaggCubeDesc, cells: &[PreaggCell], raw: &mut [u8]) -> bool {
    let mut enc = Vec::with_capacity(raw.len());
    for c in cells {
        c.encode_aos_into(cd, WireLayout::LegacyRc8, &mut enc);
    }
    let fits = enc.len() == raw.len();
    if fits {
        raw.copy_from_slice(&enc);
    }
    fits
}
/// Subtracts excluded rows from the encoded `cells`, whose new distinct lists go to `patch_dist`.
/// Returns false if the cells do not keep enough state to subtract the rows.
pub(crate) unsafe fn subtract_cells(
    cd: &SiftPreaggCubeDesc,
    raw_cells: &mut [u8],
    dist_base: u32,
    patch_dist: &mut SiftPartBuf,
    rv: &SiftDeltaRowValsC,
    rows: &[u16],
    nerows: u32,
    elem_offsets: Option<&[u32]>,
    edim: &[bool; SIFT_PREAGG_MAX_DIMS],
    emeas: &[bool; SIFT_PREAGG_MAX_MEAS],
    edist: [bool; SIFT_PREAGG_MAX_DIST],
    eenum: bool,
    reads: &SiftPreaggReadsC,
    sidecars: &SidecarReader,
) -> Result<bool, SiftError> {
    let mut cells = decode_aos_cells(cd, raw_cells)?;
    let rv = build_row_vals(rv, rows.len(), nerows as usize, edim, emeas, edist, eenum);
    let mut failed = None;
    let new_dist = subtract_granule_cells(
        cd,
        &mut cells,
        &rv,
        rows,
        elem_offsets,
        edim,
        emeas,
        edist,
        eenum,
        &reads.into(),
        dist_base,
        |dref| sidecars.distinct(dref).map_err(|err| failed = Some(err)).ok(),
    );
    if let Some(err) = failed {
        return Err(err);
    }
    let Some(new_dist) = new_dist else {
        return Ok(false);
    };
    Ok(unsafe { pg_try_call(|| part_buf_append(patch_dist, &new_dist)) }? && encode_aos_cells(cd, &cells, raw_cells))
}
/// Replaces the values of measure `m` in the encoded `cells`; false if a cell cannot take them.
pub(crate) unsafe fn repatch_cells(
    cd: &SiftPreaggCubeDesc,
    raw_cells: &mut [u8],
    rv: &SiftDeltaRowValsC,
    m: usize,
    values: &[i64],
    isnull: &[bool],
) -> Result<bool, SiftError> {
    let mut cells = decode_aos_cells(cd, raw_cells)?;
    let (edim, emeas) = ([false; SIFT_PREAGG_MAX_DIMS], [false; SIFT_PREAGG_MAX_MEAS]);
    let rv = build_row_vals(rv, values.len(), 0, &edim, &emeas, [false; SIFT_PREAGG_MAX_DIST], false);
    Ok(repatch_granule_cells(cd, &mut cells, &rv, m, values, isnull) && encode_aos_cells(cd, &cells, raw_cells))
}
