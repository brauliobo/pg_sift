use super::cache_prog::{
    CSiftPhase, CSiftResource, sift_r3_host_phase_visit, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_resource_count,
};
use super::pg;
use crate::crt::host::leaf::op;
use crate::crt::progress::{CBoundValue, IO_COUNT, IO_TEMP_BLKS_WRITTEN};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{PgExplainState, SiftErrBuf, SiftStatus};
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
    reduction: *const c_char,
    role: *const c_char,
}
pub(super) const SIFT_BOUND_HARD: c_int = 0;
pub(super) const SIFT_BOUND_OBSERVED: c_int = 2;
pub(super) const SIFT_BOUND_UNBOUNDED: c_int = 3;
pub(super) const SIFT_REDUCE_GAUGE: c_int = 1;
pub(super) const PROG_STATES: [&CStr; 6] = [
    c"starting",
    c"running",
    c"waiting",
    c"spilling",
    c"complete",
    c"failed",
];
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
        let ptr = (pg::sift_crt_pg_phases() as usize as *mut u8).cast::<CSiftPhase>();
        let len = sift_r3_host_prog_phase_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
#[inline]
pub(crate) fn resources_slice() -> &'static [CSiftResource] {
    unsafe {
        let ptr = (pg::sift_crt_pg_resources() as usize as *mut u8).cast::<CSiftResource>();
        let len = sift_r3_host_prog_resource_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
#[inline]
fn res_labels_slice() -> &'static [CResLabels] {
    unsafe {
        let ptr = (pg::sift_crt_pg_labels() as usize as *mut u8).cast::<CResLabels>();
        let len = sift_r3_host_prog_resource_count() as usize;
        sift_pg_base::guard::opt_slice(ptr, len)
    }
}
pub(super) unsafe fn datum_cstr(
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    super::ret_val::<u64>(|r| unsafe { pg::sift_crt_pg_cstring_text(s.cast_mut().cast(), r, err) })
        .map(|d| d as usize)
}
pub(super) unsafe fn datum_num(v: u64, err: *mut SiftErrBuf) -> Result<usize, SiftStatus> {
    super::ret_val::<u64>(|r| unsafe { pg::sift_crt_pg_numeric_uint(v, r, err) })
        .map(|d| d as usize)
}
pub(super) unsafe fn datum_lim_ids(
    r: &CSiftResource,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    super::ret_val::<u64>(|res| unsafe {
        pg::sift_crt_pg_text_csv(r.limits.cast_mut().cast(), res, err)
    })
    .map(|d| d as usize)
}
pub(super) struct ExplainEmitter {
    es: *mut PgExplainState,
    err: *mut SiftErrBuf,
}
impl ExplainEmitter {
    #[inline]
    pub(super) fn new(es: *mut PgExplainState, err: *mut SiftErrBuf) -> Self {
        Self { es, err }
    }
    #[inline]
    pub(super) unsafe fn text(&self, k: &CStr, v: *const c_char) -> Result<(), SiftStatus> {
        unsafe {
            pg::sift_crt_pg_explain_text(
                self.es,
                k.as_ptr().cast_mut().cast(),
                v.cast_mut().cast(),
                self.err,
            )
            .into_result()
        }
    }
    #[inline]
    pub(super) unsafe fn int(&self, k: &CStr, v: i64) -> Result<(), SiftStatus> {
        unsafe {
            pg::sift_crt_pg_explain_int(
                self.es,
                k.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                v,
                self.err,
            )
            .into_result()
        }
    }
    #[inline]
    pub(super) unsafe fn uint(&self, k: &CStr, v: u64) -> Result<(), SiftStatus> {
        unsafe {
            pg::sift_crt_pg_explain_uint(
                self.es,
                k.as_ptr().cast_mut().cast(),
                ptr::null_mut(),
                v,
                self.err,
            )
            .into_result()
        }
    }
    #[inline]
    pub(super) unsafe fn opt_uint(&self, k: &CStr, v: Option<u64>) -> Result<(), SiftStatus> {
        if let Some(val) = v {
            unsafe { self.uint(k, val)? };
        }
        Ok(())
    }
    #[inline]
    pub(super) unsafe fn open(
        &self,
        gtype: &CStr,
        label: Option<&CStr>,
        labeled: bool,
    ) -> Result<(), SiftStatus> {
        let lp = label.map_or(ptr::null_mut(), |l| l.as_ptr().cast_mut().cast());
        unsafe {
            pg::sift_crt_pg_open_group(
                self.es,
                gtype.as_ptr().cast_mut().cast(),
                lp,
                u64::from(labeled),
                self.err,
            )
            .into_result()
        }
    }
    #[inline]
    pub(super) unsafe fn close(
        &self,
        gtype: &CStr,
        label: Option<&CStr>,
        labeled: bool,
    ) -> Result<(), SiftStatus> {
        let lp = label.map_or(ptr::null_mut(), |l| l.as_ptr().cast_mut().cast());
        unsafe {
            pg::sift_crt_pg_close_group(
                self.es,
                gtype.as_ptr().cast_mut().cast(),
                lp,
                u64::from(labeled),
                self.err,
            )
            .into_result()
        }
    }
    pub(super) unsafe fn resource(&self, id: c_int) -> Result<(), SiftStatus> {
        unsafe {
            let res = &resources_slice()[id as usize];
            let ph = &phases_slice()[res.phase as usize];
            let ver = pg::sift_crt_pg_bounds_version() as i64;
            let dig = (pg::sift_crt_pg_bounds_digest() as usize as *mut u8).cast::<c_char>();
            self.int(c"Schema Version", ver)?;
            self.text(c"Schema Digest", dig)?;
            self.text(c"Operation ID", ph.operation)?;
            self.text(c"Phase ID", ph.id)?;
            self.text(c"Resource ID", res.id)?;
            self.text(c"Unit", res.unit_name)?;
            self.text(c"Kind", res.kind_name)
        }
    }
}
pub(crate) unsafe fn explain_resource_inner(
    es: *mut PgExplainState,
    id: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { ExplainEmitter::new(es, err).resource(id) }
        .err()
        .unwrap_or(SiftStatus::Ok)
}
pub(crate) unsafe fn resource_identity_inner(
    id: c_int,
    schema: *mut usize,
    identity: *mut usize,
    err: &mut SiftErrBuf,
) -> Result<*const CSiftPhase, SiftStatus> {
    let res = &resources_slice()[id as usize];
    let ph = &phases_slice()[res.phase as usize];
    let ver = unsafe { pg::sift_crt_pg_bounds_version() as usize };
    let dig = unsafe { (pg::sift_crt_pg_bounds_digest() as usize as *mut u8).cast::<c_char>() };
    unsafe {
        *schema = ver;
        *schema.add(1) = datum_cstr(dig, err)?;
        *identity = datum_cstr(ph.id, err)?;
        *identity.add(1) = datum_cstr(res.id, err)?;
        *identity.add(2) = datum_cstr(res.unit_name, err)?;
        *identity.add(3) = datum_cstr(res.kind_name, err)?;
    }
    Ok(ph as *const CSiftPhase)
}
pub(crate) unsafe fn sift_crt_resource_bounds(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { resource_bounds_res(fcinfo, err) }
        .err()
        .unwrap_or(SiftStatus::Ok)
}
unsafe fn resource_bounds_res(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        sift_r3_host_phase_visit(PhaseVisit::ProgressSqlResourceBounds as i32);
        let rsi: *mut u8 = super::ret_val(|r| pg::sift_crt_pg_init_srf(fcinfo.cast(), r, err))?;
        let mut inputs = [0u64; 128];
        let mut defaults = [0u64; 128];
        op::prog_phase_inputs(
            inputs.as_mut_ptr().cast(),
            defaults.as_mut_ptr().cast(),
            &mut *err,
        )
        .into_result()?;
        let resources = resources_slice();
        let labels = res_labels_slice();
        for (i, r) in resources.iter().enumerate() {
            let mut b = CBoundValue::unknown();
            op::prog_res_bound(
                inputs.as_ptr().cast_mut().cast(),
                (&raw mut b).cast(),
                i as i64,
                &mut *err,
            )
            .into_result()?;
            let mut v = [0usize; 19];
            let mut nulls = [false; 19];
            let p = &*resource_identity_inner(
                i as i32,
                v.as_mut_ptr(),
                v.as_mut_ptr().add(4),
                &mut *err,
            )?;
            v[2] = datum_cstr(p.operation, err)?;
            v[3] = datum_cstr(p.variant, err)?;
            v[8] = datum_cstr(labels[i].reduction, err)?;
            v[9] = datum_cstr(p.source, err)?;
            nulls[10] = r.expression.is_null();
            if !r.expression.is_null() {
                v[10] = datum_cstr(r.expression, err)?;
            }
            v[11] = datum_lim_ids(r, err)?;
            v[12] = datum_cstr(r.action, err)?;
            v[13] = datum_cstr(r.site, err)?;
            v[14] = datum_cstr(p.test_id, err)?;
            v[15] = datum_cstr(c"declared".as_ptr(), err)?;
            nulls[16] = !b.known;
            if b.known {
                v[16] = datum_num(b.value, err)?;
            }
            v[17] = datum_cstr(labels[i].role, err)?;
            let arr_d: u64 = super::ret_val(|result| {
                pg::sift_crt_pg_limit_defaults(
                    core::ptr::from_ref(r).cast_mut().cast(),
                    defaults.as_ptr().cast_mut().cast(),
                    result,
                    err,
                )
            })?;
            v[18] = arr_d as usize;
            super::crt_put_srf_row(rsi.cast(), &v, &nulls, err).into_result()?;
        }
        Ok(())
    }
}
pub(super) struct Reading {
    pub(super) id: *const c_char,
    pub(super) unit: *const c_char,
    pub(super) state: *const c_char,
    pub(super) bound_state: *const c_char,
    pub(super) reason: *const c_char,
    pub(super) bound: CBoundValue,
    pub(super) value: CBoundValue,
    pub(super) peak: CBoundValue,
    pub(super) reserved: CBoundValue,
    pub(super) gauge: bool,
    pub(super) exceeded: bool,
    pub(super) res_idx: Option<usize>,
}
impl Reading {
    pub(super) fn obs(id: *const c_char, unit: *const c_char, v: u64) -> Self {
        Self {
            id,
            unit,
            state: c"measured".as_ptr(),
            bound_state: c"observed_only".as_ptr(),
            reason: ptr::null(),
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
pub(super) struct ReportCtx {
    pub(super) rsi: *mut u8,
    pub(super) es: *mut PgExplainState,
    pub(super) scratch: *mut sift_abi::HostMemCtx,
    pub(super) local: bool,
    pub(super) truncated: bool,
    pub(super) attached: c_int,
    pub(super) finished: c_int,
    pub(super) err: *mut SiftErrBuf,
    pub(super) status: SiftStatus,
}
pub(super) struct Fields {
    pub(super) v: [usize; 50],
    pub(super) nulls: [bool; 50],
}
impl Fields {
    pub(super) fn new() -> Self {
        Self {
            v: [0; 50],
            nulls: [true; 50],
        }
    }
    pub(super) fn put(&mut self, i: usize, val: usize) {
        self.v[i] = val;
        self.nulls[i] = false;
    }
    pub(super) unsafe fn lbl(
        &mut self,
        i: usize,
        s: *const c_char,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        if !s.is_null() {
            self.put(i, unsafe { datum_cstr(s, err)? });
        }
        Ok(())
    }
    pub(super) unsafe fn qty(
        &mut self,
        i: usize,
        v: CBoundValue,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        if v.known {
            self.put(i, unsafe { datum_num(v.value, err)? });
        }
        Ok(())
    }
    pub(super) unsafe fn init_id(
        &mut self,
        epoch: i64,
        src: &CStr,
        err: *mut SiftErrBuf,
    ) -> Result<(), SiftStatus> {
        unsafe {
            self.nulls = [true; 50];
            let ver = pg::sift_crt_pg_bounds_version() as usize;
            let dig = (pg::sift_crt_pg_bounds_digest() as usize as *mut u8).cast::<c_char>();
            self.put(0, ver);
            self.lbl(1, dig, err)?;
            if epoch != 0 {
                let cid = cstr_or_empty(
                    super::pg_syms::sift_dsm_code_id()
                        .cast_mut()
                        .cast::<c_void>()
                        .cast(),
                );
                let s = format!("{cid}/{epoch}\0");
                self.lbl(2, s.as_ptr().cast(), err)?;
            }
            self.lbl(3, src.as_ptr(), err)?;
            self.put(4, sift_r3_host_my_db() as usize);
            Ok(())
        }
    }
}
