use super::cache_prog::{
    CSiftPhase, CSiftResource, sift_r3_host_phase_visit, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_resource_count,
};
use super::pg;
use crate::crt::host::cache_prog::StaticStr;
use crate::crt::host::leaf::op;
use crate::crt::progress::{CBoundValue, IO_COUNT, IO_TEMP_BLKS_WRITTEN};
use core::ffi::{CStr, c_int, c_void};
use core::ptr;
use sift_abi::PgExplainState;
use sift_host::SiftError;
use sift_pg_base::cstr::cstring_lossy;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::sql_call::SetRows;
const IO_SHARED_BLKS_READ: usize = 1;
const IO_SHARED_BLKS_WRITTEN: usize = 3;
const IO_LOCAL_BLKS_READ: usize = 5;
const IO_LOCAL_BLKS_WRITTEN: usize = 7;
const IO_TEMP_BLKS_READ: usize = 8;
use super::cache_prog::sift_r3_host_my_db;
use crate::crt::{PhaseVisit, cstr_or_empty};
#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct CResLabels {
    reduction: StaticStr,
    role: StaticStr,
}
pub(super) const SIFT_BOUND_HARD: c_int = 0;
pub(super) const SIFT_BOUND_OBSERVED: c_int = 2;
pub(super) const SIFT_BOUND_UNBOUNDED: c_int = 3;
pub(super) const SIFT_REDUCE_GAUGE: c_int = 1;
pub(super) const PROG_STATES: [&CStr; 6] = [c"starting", c"running", c"waiting", c"spilling", c"complete", c"failed"];
pub(super) const PROG_LOSSES: [Option<&CStr>; 7] = [
    None,
    Some(c"saturated"),
    Some(c"unavailable"),
    Some(c"truncated"),
    Some(c"overflow"),
    Some(c"missing worker"),
    Some(c"partial checkpoint"),
];
pub(super) const IO_NAMES: [&CStr; IO_COUNT] = [
    c"shared_blks_hit",
    c"shared_blks_read",
    c"shared_blks_dirtied",
    c"shared_blks_written",
    c"local_blks_hit",
    c"local_blks_read",
    c"local_blks_dirtied",
    c"local_blks_written",
    c"temp_blks_read",
    c"temp_blks_written",
    c"wal_records",
    c"wal_fpi",
    c"wal_bytes",
    c"range.requests",
    c"pages.delivered",
    c"cache.hits",
];
#[inline]
pub(super) fn io_byte_name(i: usize) -> Option<&'static CStr> {
    match i {
        IO_SHARED_BLKS_READ => Some(c"shared.read.bytes"),
        IO_SHARED_BLKS_WRITTEN => Some(c"shared.written.bytes"),
        IO_LOCAL_BLKS_READ => Some(c"local.read.bytes"),
        IO_LOCAL_BLKS_WRITTEN => Some(c"local.written.bytes"),
        IO_TEMP_BLKS_READ => Some(c"temp.read.bytes"),
        IO_TEMP_BLKS_WRITTEN => Some(c"temp.written.bytes"),
        _ => None,
    }
}
#[inline]
pub(crate) fn phases_slice() -> &'static [CSiftPhase] {
    unsafe {
        let ptr = pg::sift_crt_pg_phases().cast::<CSiftPhase>();
        let len = sift_r3_host_prog_phase_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
#[inline]
pub(crate) fn resources_slice() -> &'static [CSiftResource] {
    unsafe {
        let ptr = pg::sift_crt_pg_resources().cast::<CSiftResource>();
        let len = sift_r3_host_prog_resource_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
#[inline]
fn res_labels_slice() -> &'static [CResLabels] {
    unsafe {
        let ptr = pg::sift_crt_pg_labels().cast::<CResLabels>();
        let len = sift_r3_host_prog_resource_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
pub(super) fn datum_cstr(text: &CStr) -> Result<usize, SiftError> {
    // SAFETY: the text ends with a zero byte.
    unsafe { pg::sift_crt_pg_cstring_text(text.as_ptr()) }
}
pub(super) fn bounds_digest() -> &'static CStr {
    // SAFETY: the digest is a string literal of C.
    unsafe { CStr::from_ptr(pg::sift_crt_pg_bounds_digest()) }
}
pub(super) unsafe fn datum_num(v: u64) -> Result<usize, SiftError> {
    Ok(unsafe { pg::sift_crt_pg_numeric_uint(v)? } as usize)
}
pub(super) unsafe fn datum_lim_ids(r: &CSiftResource) -> Result<usize, SiftError> {
    Ok(unsafe { pg::sift_crt_pg_text_csv(crate::ffi_ptr(r.limits.as_ptr()))? } as usize)
}
pub(super) struct ExplainEmitter<'a> {
    es: &'a PgExplainState,
}
impl<'a> ExplainEmitter<'a> {
    #[inline]
    pub(super) const fn new(es: &'a PgExplainState) -> Self {
        Self { es }
    }
    fn state(&self) -> *mut PgExplainState {
        ptr::from_ref(self.es).cast_mut()
    }
    #[inline]
    pub(super) fn text(&self, k: &CStr, v: &CStr) -> Result<(), SiftError> {
        // SAFETY: the state is that of the running EXPLAIN, and both texts end with a zero byte.
        unsafe { pg::sift_crt_pg_explain_text(self.state(), k.as_ptr(), v.as_ptr()) }
    }
    #[inline]
    pub(super) fn int(&self, k: &CStr, v: i64) -> Result<(), SiftError> {
        unsafe { pg::sift_crt_pg_explain_int(self.state(), k.as_ptr(), ptr::null(), v) }
    }
    #[inline]
    pub(super) fn uint(&self, k: &CStr, v: u64) -> Result<(), SiftError> {
        unsafe { pg::sift_crt_pg_explain_uint(self.state(), k.as_ptr(), ptr::null(), v) }
    }
    #[inline]
    pub(super) fn opt_uint(&self, k: &CStr, v: Option<u64>) -> Result<(), SiftError> {
        if let Some(val) = v {
            self.uint(k, val)?;
        }
        Ok(())
    }
    #[inline]
    pub(super) fn open(&self, gtype: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), SiftError> {
        let lp = label.map_or(ptr::null_mut(), |l| crate::ffi_ptr(l.as_ptr()));
        unsafe { pg::sift_crt_pg_open_group(self.state(), crate::ffi_ptr(gtype.as_ptr()), lp, u64::from(labeled)) }
    }
    #[inline]
    pub(super) fn close(&self, gtype: &CStr, label: Option<&CStr>, labeled: bool) -> Result<(), SiftError> {
        let lp = label.map_or(ptr::null_mut(), |l| crate::ffi_ptr(l.as_ptr()));
        unsafe { pg::sift_crt_pg_close_group(self.state(), crate::ffi_ptr(gtype.as_ptr()), lp, u64::from(labeled)) }
    }
    pub(super) fn resource(&self, id: c_int) -> Result<(), SiftError> {
        unsafe {
            let res = &resources_slice()[id as usize];
            let ph = &phases_slice()[res.phase as usize];
            let ver = pg::sift_crt_pg_bounds_version() as i64;
            self.int(c"Schema Version", ver)?;
            self.text(c"Schema Digest", bounds_digest())?;
            self.text(c"Operation ID", ph.operation.text())?;
            self.text(c"Phase ID", ph.id.text())?;
            self.text(c"Resource ID", res.id.text())?;
            self.text(c"Unit", res.unit_name.text())?;
            self.text(c"Kind", res.kind_name.text())
        }
    }
}
pub(crate) fn explain_resource_inner(es: &PgExplainState, id: c_int) -> Result<(), SiftError> {
    ExplainEmitter::new(es).resource(id)
}
/// The columns that name resource `id`: those of its schema, and those of its identity.
pub(crate) fn resource_identity_inner(id: c_int) -> Result<([usize; 2], [usize; 4], &'static CSiftPhase), SiftError> {
    let res = &resources_slice()[id as usize];
    let ph = &phases_slice()[res.phase as usize];
    // SAFETY: it reads a constant of C.
    let version = unsafe { pg::sift_crt_pg_bounds_version() as usize };
    let schema = [version, datum_cstr(bounds_digest())?];
    let identity = [
        datum_cstr(ph.id.text())?,
        datum_cstr(res.id.text())?,
        datum_cstr(res.unit_name.text())?,
        datum_cstr(res.kind_name.text())?,
    ];
    Ok((schema, identity, ph))
}
pub(crate) fn sift_crt_resource_bounds(rows: &mut SetRows<'_>) -> Result<(), SiftError> {
    // SAFETY: the labels and resources are static tables, and the values are made for their columns.
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlResourceBounds as i32);
        let mut inputs = [0u64; 128];
        let mut defaults = [0u64; 128];
        op::prog_phase_inputs(inputs.as_mut_ptr().cast(), defaults.as_mut_ptr().cast())?;
        let resources = resources_slice();
        let labels = res_labels_slice();
        for (i, r) in resources.iter().enumerate() {
            let mut b = CBoundValue::unknown();
            op::prog_res_bound(crate::ffi_ptr(inputs.as_ptr()), (&raw mut b).cast(), i as i64)?;
            let mut v = [0usize; 19];
            let mut nulls = [false; 19];
            let (schema, identity, p) = resource_identity_inner(i as i32)?;
            v[..2].copy_from_slice(&schema);
            v[4..8].copy_from_slice(&identity);
            v[2] = datum_cstr(p.operation.text())?;
            v[3] = datum_cstr(p.variant.text())?;
            v[8] = datum_cstr(labels[i].reduction.text())?;
            v[9] = datum_cstr(p.source.text())?;
            nulls[10] = r.expression.get().is_none();
            if let Some(expression) = r.expression.get() {
                v[10] = datum_cstr(expression)?;
            }
            v[11] = datum_lim_ids(r)?;
            v[12] = datum_cstr(r.action.text())?;
            v[13] = datum_cstr(r.site.text())?;
            v[14] = datum_cstr(p.test_id.text())?;
            v[15] = datum_cstr(c"declared")?;
            nulls[16] = !b.known;
            if b.known {
                v[16] = datum_num(b.value)?;
            }
            v[17] = datum_cstr(labels[i].role.text())?;
            v[18] = pg::sift_crt_pg_limit_defaults(
                crate::ffi_ptr(core::ptr::from_ref(r)),
                crate::ffi_ptr(defaults.as_ptr()),
            )? as usize;
            rows.put(&v, &nulls)?;
        }
        Ok(())
    }
}
pub(super) struct Reading<'a> {
    pub(super) id: &'a CStr,
    pub(super) unit: &'a CStr,
    pub(super) state: &'static CStr,
    pub(super) bound_state: &'static CStr,
    pub(super) reason: Option<&'a CStr>,
    pub(super) bound: CBoundValue,
    pub(super) value: CBoundValue,
    pub(super) peak: CBoundValue,
    pub(super) reserved: CBoundValue,
    pub(super) gauge: bool,
    pub(super) exceeded: bool,
    pub(super) res_idx: Option<usize>,
}
impl<'a> Reading<'a> {
    pub(super) fn obs(id: &'a CStr, unit: &'a CStr, v: u64) -> Self {
        Self {
            id,
            unit,
            state: c"measured",
            bound_state: c"observed_only",
            reason: None,
            bound: CBoundValue::unknown(),
            value: CBoundValue::known(v),
            peak: CBoundValue::unknown(),
            reserved: CBoundValue::unknown(),
            gauge: false,
            exceeded: false,
            res_idx: None,
        }
    }
    pub(super) fn has_rem(&self) -> bool {
        let Some(ri) = self.res_idx else {
            return false;
        };
        let r = &resources_slice()[ri];
        r.kind == SIFT_BOUND_HARD && self.bound.known && self.value.known
    }
}
/// Where the readings of a report go.
pub(super) enum Sink<'a, 'c> {
    Explain(&'a PgExplainState),
    Rows { rows: &'a mut SetRows<'c>, scratch: PgMemCtx<'static> },
}
pub(super) struct ReportCtx<'a, 'c> {
    pub(super) sink: Sink<'a, 'c>,
    pub(super) local: bool,
    pub(super) truncated: bool,
    pub(super) attached: c_int,
    pub(super) finished: c_int,
}
pub(super) struct Fields {
    pub(super) v: [usize; 50],
    pub(super) nulls: [bool; 50],
}
impl Fields {
    pub(super) fn new() -> Self {
        Self { v: [0; 50], nulls: [true; 50] }
    }
    pub(super) fn put(&mut self, i: usize, val: usize) {
        self.v[i] = val;
        self.nulls[i] = false;
    }
    pub(super) fn lbl(&mut self, i: usize, text: &CStr) -> Result<(), SiftError> {
        self.put(i, datum_cstr(text)?);
        Ok(())
    }
    pub(super) unsafe fn qty(&mut self, i: usize, v: CBoundValue) -> Result<(), SiftError> {
        if v.known {
            self.put(i, unsafe { datum_num(v.value)? });
        }
        Ok(())
    }
    pub(super) unsafe fn init_id(&mut self, epoch: i64, src: &CStr) -> Result<(), SiftError> {
        unsafe {
            self.nulls = [true; 50];
            let ver = pg::sift_crt_pg_bounds_version() as usize;
            self.put(0, ver);
            self.lbl(1, bounds_digest())?;
            if epoch != 0 {
                let cid = cstr_or_empty(super::pg_syms::sift_dsm_code_id().cast_mut().cast::<c_void>().cast());
                self.lbl(2, &cstring_lossy(format!("{cid}/{epoch}")))?;
            }
            self.lbl(3, src)?;
            self.put(4, sift_r3_host_my_db() as usize);
            Ok(())
        }
    }
}
