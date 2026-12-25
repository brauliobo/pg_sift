//! Progress SQL SRF and Explain orchestration (part 1: bounds, identity, reading types).

use super::cache_prog::{
    CSiftPhase, CSiftResource, sift_r3_host_phase_visit, sift_r3_host_prog_phase_count,
    sift_r3_host_prog_resource_count,
};
use super::{
    OP_DATUM_CSTR_TEXT, OP_DATUM_NUM_U64, OP_DATUM_NUMERIC_SUB, OP_DATUM_TEXT_ARR_CSV,
    OP_EXPLAIN_CLOSE_GRP, OP_EXPLAIN_OPEN_GRP, OP_EXPLAIN_PROP_INT, OP_EXPLAIN_PROP_TEXT,
    OP_EXPLAIN_PROP_UINT, OP_LIM_DEFAULTS_ARR, OP_PROG_PHASE_INPUTS, OP_PROG_RES_BOUND,
    OP_SRF_INIT, OP_TUPLESTORE_PUT, Q_BOUNDS_DIGEST, Q_BOUNDS_VER, Q_DSM_CODE_ID, Q_MY_DB,
    Q_PHASES_PTR, Q_RES_LABELS_PTR, Q_RESOURCES_PTR, crt_q, crt_q_ptr, crt_ret_ptr, crt_ret_u64,
    crt_void,
};
use crate::r3_core_ffi::progress::{CBoundValue, IO_COUNT, IO_TEMP_BLKS_WRITTEN};
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
const IO_SHARED_BLKS_READ: usize = 1;
const IO_SHARED_BLKS_WRITTEN: usize = 3;
const IO_LOCAL_BLKS_READ: usize = 5;
const IO_LOCAL_BLKS_WRITTEN: usize = 7;
const IO_TEMP_BLKS_READ: usize = 8;
use super::cache_prog::sift_r3_host_my_db;
use crate::r3_core_ffi::{R3PhaseVisit, cstr_or_empty, st_try};

// ---- Progress SQL SRF & Explain orchestration (moved completely from `core_cache_prog.c`) ----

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
pub(crate) unsafe fn phases_slice() -> &'static [CSiftPhase] {
    // SAFETY: C owns static `sift_phases[SIFT_PHASE_COUNT]`.
    unsafe {
        let ptr = crt_q_ptr(Q_PHASES_PTR, ptr::null(), ptr::null(), 0).cast::<CSiftPhase>();
        let len = sift_r3_host_prog_phase_count() as usize;
        core::slice::from_raw_parts(ptr, len)
    }
}

#[inline]
pub(crate) unsafe fn resources_slice() -> &'static [CSiftResource] {
    // SAFETY: C owns static `sift_resources[SIFT_RESOURCE_COUNT]`.
    unsafe {
        let ptr = crt_q_ptr(Q_RESOURCES_PTR, ptr::null(), ptr::null(), 0).cast::<CSiftResource>();
        let len = sift_r3_host_prog_resource_count() as usize;
        core::slice::from_raw_parts(ptr, len)
    }
}

#[inline]
unsafe fn res_labels_slice() -> &'static [CResLabels] {
    // SAFETY: C owns static `r3_res_labels[SIFT_RESOURCE_COUNT]`.
    unsafe {
        let ptr = crt_q_ptr(Q_RES_LABELS_PTR, ptr::null(), ptr::null(), 0).cast::<CResLabels>();
        let len = sift_r3_host_prog_resource_count() as usize;
        core::slice::from_raw_parts(ptr, len)
    }
}

pub(super) unsafe fn datum_cstr(
    s: *const c_char,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut d = 0u64;
    // SAFETY: converts C string to PG `text` datum under `SIFT_HOST_TRY`.
    let st = unsafe {
        crt_ret_u64(
            OP_DATUM_CSTR_TEXT,
            &[s.cast_mut().cast()],
            &[],
            &[],
            &mut d,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(d as usize)
    } else {
        Err(st)
    }
}

pub(super) unsafe fn datum_num(v: u64, err: *mut SiftErrBuf) -> Result<usize, SiftStatus> {
    let mut d = 0u64;
    // SAFETY: converts u64 to PG `numeric` datum under `SIFT_HOST_TRY`.
    let st = unsafe { crt_ret_u64(OP_DATUM_NUM_U64, &[], &[v], &[], &mut d, err) };
    if st == SiftStatus::Ok {
        Ok(d as usize)
    } else {
        Err(st)
    }
}

pub(super) unsafe fn datum_lim_ids(
    r: &CSiftResource,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let mut d = 0u64;
    // SAFETY: splits CSV limits string into PG text array under `SIFT_HOST_TRY`.
    let st = unsafe {
        crt_ret_u64(
            OP_DATUM_TEXT_ARR_CSV,
            &[r.limits.cast_mut().cast()],
            &[],
            &[],
            &mut d,
            err,
        )
    };
    if st == SiftStatus::Ok {
        Ok(d as usize)
    } else {
        Err(st)
    }
}

pub(super) unsafe fn explain_text(
    es: *mut c_void,
    k: &CStr,
    v: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ExplainPropertyText` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_EXPLAIN_PROP_TEXT,
            &[es, k.as_ptr().cast_mut().cast(), v.cast_mut().cast()],
            &[],
            &[],
            err,
        )
    }
}

pub(super) unsafe fn explain_int(
    es: *mut c_void,
    k: &CStr,
    unit: *const c_char,
    v: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ExplainPropertyInteger` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_EXPLAIN_PROP_INT,
            &[es, k.as_ptr().cast_mut().cast(), unit.cast_mut().cast()],
            &[],
            &[v],
            err,
        )
    }
}

pub(super) unsafe fn explain_uint(
    es: *mut c_void,
    k: &CStr,
    unit: *const c_char,
    v: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `ExplainPropertyUInteger` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_EXPLAIN_PROP_UINT,
            &[es, k.as_ptr().cast_mut().cast(), unit.cast_mut().cast()],
            &[v],
            &[],
            err,
        )
    }
}

pub(super) unsafe fn explain_open(
    es: *mut c_void,
    gtype: &CStr,
    label: Option<&CStr>,
    labeled: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lp = label.map_or(ptr::null_mut(), |l| l.as_ptr().cast_mut().cast());
    // SAFETY: `ExplainOpenGroup` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_EXPLAIN_OPEN_GRP,
            &[es, gtype.as_ptr().cast_mut().cast(), lp],
            &[u64::from(labeled)],
            &[],
            err,
        )
    }
}

pub(super) unsafe fn explain_close(
    es: *mut c_void,
    gtype: &CStr,
    label: Option<&CStr>,
    labeled: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let lp = label.map_or(ptr::null_mut(), |l| l.as_ptr().cast_mut().cast());
    // SAFETY: `ExplainCloseGroup` under `SIFT_HOST_TRY`.
    unsafe {
        crt_void(
            OP_EXPLAIN_CLOSE_GRP,
            &[es, gtype.as_ptr().cast_mut().cast(), lp],
            &[u64::from(labeled)],
            &[],
            err,
        )
    }
}

pub(crate) unsafe fn explain_resource_inner(
    es: *mut c_void,
    id: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: static tables owned by C.
    let res = unsafe { &resources_slice()[id as usize] };
    let ph = unsafe { &phases_slice()[res.phase as usize] };
    let ver = unsafe { crt_q(Q_BOUNDS_VER, ptr::null(), ptr::null(), 0) as i64 };
    let dig = unsafe { crt_q_ptr(Q_BOUNDS_DIGEST, ptr::null(), ptr::null(), 0).cast::<c_char>() };
    // SAFETY: forwards to `ExplainProperty*` under `SIFT_HOST_TRY`.
    unsafe {
        st_try!(explain_int(es, c"Schema Version", ptr::null(), ver, err));
        st_try!(explain_text(es, c"Schema Digest", dig, err));
        st_try!(explain_text(es, c"Operation ID", ph.operation, err));
        st_try!(explain_text(es, c"Phase ID", ph.id, err));
        st_try!(explain_text(es, c"Resource ID", res.id, err));
        st_try!(explain_text(es, c"Unit", res.unit_name, err));
        explain_text(es, c"Kind", res.kind_name, err)
    }
}

pub(crate) unsafe fn resource_identity_inner(
    id: c_int,
    schema: *mut usize,
    identity: *mut usize,
    err: *mut SiftErrBuf,
) -> Result<*const CSiftPhase, SiftStatus> {
    // SAFETY: static tables owned by C.
    let res = unsafe { &resources_slice()[id as usize] };
    let ph = unsafe { &phases_slice()[res.phase as usize] };
    let ver = unsafe { crt_q(Q_BOUNDS_VER, ptr::null(), ptr::null(), 0) as usize };
    let dig = unsafe { crt_q_ptr(Q_BOUNDS_DIGEST, ptr::null(), ptr::null(), 0).cast::<c_char>() };
    // SAFETY: populates caller datum arrays.
    unsafe {
        *schema.add(0) = ver;
        *schema.add(1) = datum_cstr(dig, err)?;
        *identity.add(0) = datum_cstr(ph.id, err)?;
        *identity.add(1) = datum_cstr(res.id, err)?;
        *identity.add(2) = datum_cstr(res.unit_name, err)?;
        *identity.add(3) = datum_cstr(res.kind_name, err)?;
    }
    Ok(ph as *const CSiftPhase)
}

pub(crate) unsafe extern "C" fn sift_crt_resource_bounds(
    fcinfo: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: phase visit + SRF init.
    unsafe { sift_r3_host_phase_visit(R3PhaseVisit::ProgressSqlResourceBounds as i32) };
    let mut rsi: *mut c_void = ptr::null_mut();
    st_try!(unsafe { crt_ret_ptr(OP_SRF_INIT, &[fcinfo], &[], &[], &mut rsi, err) });

    // Opaque stack storage for `SiftPhaseInputs` (evaluated in C via generated `bounds_eval.h`).
    let mut inputs = [0u64; 128];
    let mut defaults = [0u64; 128];
    st_try!(unsafe {
        crt_void(
            OP_PROG_PHASE_INPUTS,
            &[inputs.as_mut_ptr().cast(), defaults.as_mut_ptr().cast()],
            &[],
            &[],
            err,
        )
    });

    // SAFETY: reads static tables.
    let resources = unsafe { resources_slice() };
    let labels = unsafe { res_labels_slice() };
    for (i, r) in resources.iter().enumerate() {
        let mut b = CBoundValue::unknown();
        st_try!(unsafe {
            crt_void(
                OP_PROG_RES_BOUND,
                &[inputs.as_ptr().cast_mut().cast(), (&raw mut b).cast()],
                &[],
                &[i as i64],
                err,
            )
        });
        let mut v = [0usize; 19];
        let mut nulls = [false; 19];
        let p = match unsafe {
            resource_identity_inner(i as c_int, v.as_mut_ptr(), v.as_mut_ptr().add(4), err)
        } {
            Ok(p) => unsafe { &*p },
            Err(st) => return st,
        };
        macro_rules! put_s {
            ($idx:expr, $ptr:expr) => {
                match unsafe { datum_cstr($ptr, err) } {
                    Ok(d) => v[$idx] = d,
                    Err(st) => return st,
                }
            };
        }
        put_s!(2, p.operation);
        put_s!(3, p.variant);
        put_s!(8, labels[i].reduction);
        put_s!(9, p.source);
        nulls[10] = r.expression.is_null();
        if !r.expression.is_null() {
            put_s!(10, r.expression);
        }
        v[11] = match unsafe { datum_lim_ids(r, err) } {
            Ok(d) => d,
            Err(st) => return st,
        };
        put_s!(12, r.action);
        put_s!(13, r.site);
        put_s!(14, p.test_id);
        put_s!(15, c"declared".as_ptr());
        nulls[16] = !b.known;
        if b.known {
            v[16] = match unsafe { datum_num(b.value, err) } {
                Ok(d) => d,
                Err(st) => return st,
            };
        }
        put_s!(17, labels[i].role);
        let mut arr_d = 0u64;
        st_try!(unsafe {
            crt_ret_u64(
                OP_LIM_DEFAULTS_ARR,
                &[
                    (r as *const CSiftResource).cast_mut().cast(),
                    defaults.as_ptr().cast_mut().cast(),
                ],
                &[],
                &[],
                &mut arr_d,
                err,
            )
        });
        v[18] = arr_d as usize;
        st_try!(unsafe { super::crt_put_srf_row(rsi, &v, &nulls, err) });
    }
    SiftStatus::Ok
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

    pub(super) unsafe fn has_rem(&self) -> bool {
        let Some(ri) = self.res_idx else {
            return false;
        };
        // SAFETY: static resources table.
        let r = unsafe { &resources_slice()[ri] };
        r.kind == SIFT_BOUND_HARD && self.bound.known && self.value.known
    }
}

pub(super) struct ReportCtx {
    pub(super) rsi: *mut c_void,
    pub(super) es: *mut c_void,
    pub(super) scratch: *mut c_void,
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
    ) -> SiftStatus {
        if s.is_null() {
            return SiftStatus::Ok;
        }
        // SAFETY: converts C string to PG datum.
        match unsafe { datum_cstr(s, err) } {
            Ok(d) => {
                self.put(i, d);
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
    pub(super) unsafe fn qty(
        &mut self,
        i: usize,
        v: CBoundValue,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if !v.known {
            return SiftStatus::Ok;
        }
        // SAFETY: converts u64 to PG numeric datum.
        match unsafe { datum_num(v.value, err) } {
            Ok(d) => {
                self.put(i, d);
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
    pub(super) unsafe fn init_id(
        &mut self,
        epoch: i64,
        src: &CStr,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        self.nulls = [true; 50];
        let ver = unsafe { crt_q(Q_BOUNDS_VER, ptr::null(), ptr::null(), 0) as usize };
        let dig =
            unsafe { crt_q_ptr(Q_BOUNDS_DIGEST, ptr::null(), ptr::null(), 0).cast::<c_char>() };
        self.put(0, ver);
        st_try!(unsafe { self.lbl(1, dig, err) });
        if epoch != 0 {
            let cid = unsafe {
                cstr_or_empty(crt_q_ptr(Q_DSM_CODE_ID, ptr::null(), ptr::null(), 0).cast())
            };
            let s = format!("{cid}/{epoch}\0");
            st_try!(unsafe { self.lbl(2, s.as_ptr().cast(), err) });
        }
        st_try!(unsafe { self.lbl(3, src.as_ptr(), err) });
        self.put(4, unsafe { sift_r3_host_my_db() as usize });
        SiftStatus::Ok
    }
}
