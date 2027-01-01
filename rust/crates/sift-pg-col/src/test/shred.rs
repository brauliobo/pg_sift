use crate::host::f2_store::sift_rs_shred_spec_parse;
use crate::host::types::{CSiftShredColDef, CSiftShredSpec};
use crate::pg_prim::sift_cpg_palloc;
use crate::pg_prim::{sift_cpg_mcxt_current, sift_cpg_srf_put};
use crate::shred::abi::{
    CSiftShred, CSiftShredLimits, CSiftShredVal, SIFT_SHRED_ASTEXT, SIFT_SHRED_BOOL, SIFT_SHRED_FLOAT4,
    SIFT_SHRED_FLOAT8, SIFT_SHRED_MAP, SIFT_SHRED_TEXT, SIFT_SHRED_VALUE, is_textual,
};
use crate::shred::core::ShredKeyAction;
use crate::shred::host::JbContainer;
use crate::shred::pg::{shred_value_rc, sift_rs_shred_jsonb};
use crate::shred::recheck::CSiftShredRecheck;
use core::cmp::Ordering;
use core::ffi::{CStr, c_char};
use core::ptr;
use sift_abi::float::f8_order;
use sift_abi::{HostCallInfo, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::c::CAbiHost;

use sift_pg_sys::pg::{double_to_shortest_decimal_buf, float_to_shortest_decimal_buf};
use sift_shred::dyn_jsonb::{DynBuilder, DynConfig, DynPart};
use sift_shred::jsonb::JsonbContainer;
const STATE_NAMES: [&str; 4] = ["absent", "null", "value", "overflow"];
use crate::common::{SRC_JSONCAST, SRC_TEXTIO};
unsafe extern "C" {
    fn sift_cpg_errdata_msg(edata: *const sift_abi::PgErrorData) -> *const c_char;
}
fn state_counts(states: &[u8]) -> [u32; 4] {
    let mut counts = [0; 4];
    states.iter().for_each(|&state| counts[usize::from(state & 3)] += 1);
    counts
}
fn value_bounds<T: Copy>(states: &[u8], vals: &[T], order: impl Fn(T, T) -> Ordering) -> Option<(T, T)> {
    let set = states.iter().zip(vals).filter(|&(&state, _)| state == SIFT_SHRED_VALUE).map(|(_, &val)| val);
    set.map(|val| (val, val)).reduce(|(lo, hi), (val, _)| {
        (if order(val, lo).is_lt() { val } else { lo }, if order(val, hi).is_gt() { val } else { hi })
    })
}
fn fmt_f64_pg(v: f64) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        double_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast()).to_string_lossy().into_owned()
    }
}
fn fmt_f32_pg(v: f32) -> String {
    unsafe {
        let mut buf = [0u8; 32];
        float_to_shortest_decimal_buf(v, buf.as_mut_ptr().cast());
        CStr::from_ptr(buf.as_ptr().cast()).to_string_lossy().into_owned()
    }
}
fn render_value(sh: &CSiftShred, cd: &CSiftShredColDef, v: &CSiftShredVal) -> String {
    // SAFETY: `cd.ty` selects the active field of the `CSiftShredVal` union.
    unsafe {
        match cd.ty {
            SIFT_SHRED_BOOL => if v.i != 0 { "true" } else { "false" }.to_owned(),
            SIFT_SHRED_FLOAT4 => fmt_f32_pg(v.f as f32),
            SIFT_SHRED_FLOAT8 => fmt_f64_pg(v.f),
            SIFT_SHRED_TEXT | SIFT_SHRED_ASTEXT => String::from_utf8_lossy(sh.text_slice(v.s)).into_owned(),
            _ => format!("{}", v.i),
        }
    }
}
fn text_datum(s: &str) -> Result<usize, SiftError> {
    crate::pg_prim::text_datum_bytes(s.as_bytes())
}
fn put_shred_row(
    rsi: crate::pg_prim::Rows<'_>,
    kind: &str,
    path: &str,
    pos: (i32, i32),
    key: Option<&str>,
    state: &str,
    val: Option<&str>,
) -> Result<(), SiftError> {
    let (parent, ord) = pos;
    let nulls = [false, false, parent < 0, ord < 0, key.is_none(), false, val.is_none()];
    let vals = [
        text_datum(kind)?,
        text_datum(path)?,
        (parent as isize) as usize,
        (ord as isize) as usize,
        match key {
            Some(k) => text_datum(k)?,
            None => 0,
        },
        text_datum(state)?,
        match val {
            Some(v) => text_datum(v)?,
            None => 0,
        },
    ];
    unsafe { sift_cpg_srf_put(&*rsi.as_ptr(), &vals, &nulls) }
}
unsafe fn parse_spec(spec_text: &CStr) -> Result<&CSiftShredSpec, SiftError> {
    let spec = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
        sift_rs_shred_spec_parse(spec_text.as_ptr(), false, output, eb)
    })?;
    unsafe { spec.as_ref() }.ok_or_else(|| SiftError::invalid("missing shred specification"))
}
pub(super) unsafe fn sift_rs_test_shred(
    fcinfo: &HostCallInfo,
    jb: JbContainer<'_>,
    spec_text: &CStr,
    max_elems: u32,
    max_bytes: u32,
) -> Result<(), SiftError> {
    unsafe {
        let spec = parse_spec(spec_text)?;
        let lim = CSiftShredLimits { max_elems, max_bytes, max_keys: 0 };
        let mut owner = CSiftShred::create(Some(spec), Some(&lim), false)?;
        let sh = owner.in_place();

        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        sift_rs_shred_jsonb(sh, jb)?;
        let sp_ref = sh.spec();
        for (c, cd) in sp_ref.cols.iter().enumerate() {
            let g = cd.group as usize;
            let gv = sh.group(g);
            let n = gv.n as usize;
            let mut parents = vec![0u32; n + 16];
            if cd.group != 0 {
                crate::shred::abi::CSiftShredDoc::expand_parents(sh.group(g).ends, &mut parents);
            }
            let path = sift_pg_base::guard::cstr_or_empty(cd.name);
            let is_map = sp_ref.groups()[g].kind == SIFT_SHRED_MAP;
            let cv = sh.col(c, n);
            for i in 0..n {
                let key_s = if is_map {
                    gv.keyids.get(i).and_then(|&id| sh.dict_key(id)).map(|kb| String::from_utf8_lossy(kb).into_owned())
                } else {
                    None
                };
                let st = cv.state[i];
                let val_s = if st == SIFT_SHRED_VALUE { Some(render_value(sh, cd, &cv.val[i])) } else { None };
                put_shred_row(
                    rsi,
                    "col",
                    path,
                    (if cd.group != 0 { parents[i] as i32 } else { -1 }, i as i32),
                    key_s.as_deref(),
                    STATE_NAMES[(st as usize).min(3)],
                    val_s.as_deref(),
                )?;
            }
        }
        for (g, gdef) in sp_ref.groups().iter().enumerate().skip(1) {
            let gname = sift_pg_base::guard::cstr_or_empty(gdef.name);
            let gv = sh.group(g);
            for p in 0..gv.ends.len() {
                let lo = if p == 0 { 0 } else { gv.ends[p - 1] };
                let (hi, lstate) = (gv.ends[p], gv.lstate[p]);
                let cnt = format!("{}", hi - lo);
                put_shred_row(
                    rsi,
                    "list",
                    gname,
                    (p as i32, lo as i32),
                    None,
                    STATE_NAMES[(lstate as usize).min(3)],
                    Some(&cnt),
                )?;
            }
        }
        for (c, cd) in sp_ref.cols.iter().enumerate() {
            let ovf = sh.col(c, 0).ovf;
            if ovf != 0 {
                let cname = sift_pg_base::guard::cstr_or_empty(cd.name);
                let r = format!("{ovf}");
                put_shred_row(rsi, "ovf", cname, (-1, -1), None, "overflow", Some(&r))?;
            }
        }
        Ok(())
    }
}
pub(super) unsafe fn sift_rs_test_shred_payloads(
    fcinfo: &HostCallInfo,
    jb: JbContainer<'_>,
    spec_text: &CStr,
    att_bytes: &[u8],
) -> Result<(), SiftError> {
    unsafe {
        let spec = parse_spec(spec_text)?;
        let mut owner = CSiftShred::create(Some(spec), None, false)?;
        let sh = owner.in_place();
        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        sh.enable_jsonb_payloads();
        sh.begin()?;
        let _ = sh.enter(false)?;
        sh.in_row();
        sh.clear_event();

        if sh.key(att_bytes)? != ShredKeyAction::Skip {
            shred_value_rc(sh, jb, None)?;
        }
        sh.leave();
        sh.finish()?;
        for pay_rec in sh.doc_pays() {
            let Some((pay, _ptag)) = sh.doc().find_pay(pay_rec.key, pay_rec.slot) else {
                continue;
            };
            let copy = sift_cpg_palloc(None, pay.len(), false)?;
            sift_pg_base::guard::copy_opt(pay.as_ptr(), copy.cast::<u8>(), pay.len());
            let vals = [pay_rec.key as usize, pay_rec.slot as usize, copy as usize];
            let nulls = [false; 3];
            sift_cpg_srf_put(&*rsi.as_ptr(), &vals, &nulls)?;
        }
        Ok(())
    }
}
pub(super) unsafe fn sift_rs_test_shred_recheck(
    fcinfo: &HostCallInfo,
    jb: JbContainer<'_>,
    spec_text: &CStr,
    mode_s: &str,
) -> Result<(), SiftError> {
    unsafe {
        let mode_byte = match mode_s {
            "cast" => SRC_JSONCAST,
            "text" => SRC_TEXTIO,
            _ => {
                return Err(SiftError::invalid(format!("mode is cast or text, not \"{mode_s}\"")));
            }
        };
        let spec = parse_spec(spec_text)?;
        let mut owner = CSiftShred::create(Some(spec), None, false)?;
        let sh = owner.in_place();
        let cur = sift_cpg_mcxt_current();
        let rc = CSiftShredRecheck::create(&*cur, spec)?;
        rc.fill_col_modes(mode_byte);
        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        rc.begin();
        sh.begin()?;
        shred_value_rc(sh, jb, Some(rc))?;
        sh.finish()?;
        let err_msg = rc.error_data().map(|ed| {
            let mp = sift_cpg_errdata_msg(ed);
            sift_pg_base::guard::cstr_or_empty(mp).to_owned()
        });
        let sp_ref = sh.spec();
        for (c, cd) in sp_ref.cols.iter().enumerate() {
            let cv = sh.col(c, 1);
            let st = cv.state[0];
            let val_s = if st == SIFT_SHRED_VALUE { render_value(sh, cd, &cv.val[0]) } else { String::new() };
            let cname = sift_pg_base::guard::cstr_or_empty(cd.name);
            let nulls = [false, false, st != SIFT_SHRED_VALUE, err_msg.is_none()];
            let vals = [
                text_datum(cname)?,
                text_datum(STATE_NAMES[(st as usize).min(3)])?,
                text_datum(&val_s)?,
                match &err_msg {
                    Some(m) => text_datum(m)?,
                    None => 0,
                },
            ];
            sift_cpg_srf_put(&*rsi.as_ptr(), &vals, &nulls)?;
        }
        Ok(())
    }
}
unsafe fn with_shred_srf<F>(fcinfo: &HostCallInfo, spec_text: &CStr, f: F) -> Result<(), SiftError>
where
    F: FnOnce(&mut CSiftShred, crate::pg_prim::Rows<'_>) -> Result<(), SiftError>,
{
    unsafe {
        let spec = parse_spec(spec_text)?;
        let mut owner = CSiftShred::create(Some(spec), None, false)?;
        let sh = owner.in_place();
        let rsi = crate::pg_prim::init_srf(fcinfo)?;
        f(sh, rsi)
    }
}
pub(super) unsafe fn sift_rs_test_shred_summary(
    fcinfo: &HostCallInfo,
    jb: JbContainer<'_>,
    spec_text: &CStr,
) -> Result<(), SiftError> {
    unsafe {
        with_shred_srf(fcinfo, spec_text, |sh, rsi| {
            sift_rs_shred_jsonb(sh, jb)?;
            let sp_ref = sh.spec();
            for (c, cd) in sp_ref.cols.iter().enumerate() {
                let n = sh.group(cd.group as usize).n;
                let cv = sh.col(c, n as usize);
                let counts = state_counts(cv.state);
                let lo_hi = if cd.ty == SIFT_SHRED_FLOAT4 || cd.ty == SIFT_SHRED_FLOAT8 {
                    let vals: *const f64 = cv.val.as_ptr().cast();
                    let vals = sift_pg_base::guard::opt_slice(vals, n as usize);
                    value_bounds(cv.state, vals, f8_order).map(|(lo, hi)| (fmt_f64_pg(lo), fmt_f64_pg(hi)))
                } else if is_textual(cd.ty) {
                    None
                } else {
                    let vals: *const i64 = cv.val.as_ptr().cast();
                    let vals = sift_pg_base::guard::opt_slice(vals, n as usize);
                    value_bounds(cv.state, vals, |a, b| a.cmp(&b)).map(|(lo, hi)| (lo.to_string(), hi.to_string()))
                };
                let cname = sift_pg_base::guard::cstr_or_empty(cd.name);
                let nulls = [false, false, false, false, false, lo_hi.is_none(), lo_hi.is_none()];
                let (d5, d6) = match &lo_hi {
                    Some((lo, hi)) => (text_datum(lo)?, text_datum(hi)?),
                    None => (0, 0),
                };
                let vals = [
                    text_datum(cname)?,
                    counts[0] as usize,
                    counts[1] as usize,
                    counts[2] as usize,
                    counts[3] as usize,
                    d5,
                    d6,
                ];
                sift_cpg_srf_put(&*rsi.as_ptr(), &vals, &nulls)?;
            }
            Ok(())
        })
    }
}
pub fn sift_rs_test_shred_count_vals(sh: &CSiftShred) -> i64 {
    let sp = sh.spec();
    let mut total = 0i64;
    for (c, def) in sp.cols.iter().enumerate() {
        let n = sh.group(def.group as usize).n;
        let cv = sh.col(c, n as usize);
        let counts = state_counts(cv.state);
        total += i64::from(counts[SIFT_SHRED_VALUE as usize]);
    }
    total
}
#[derive(Copy, Clone, Debug)]
pub(super) struct DynJsonbProbe<'a> {
    pub key: &'a [u8],
    pub lo: i64,
    pub hi: i64,
    pub val: i64,
    pub text: &'a [u8],
}
pub(super) unsafe fn sift_rs_test_dyn_jsonb_roundtrip<'a>(
    rsi: crate::pg_prim::Rows<'_>,
    limits: (i32, i32),
    probe: DynJsonbProbe<'_>,
    batch: impl Iterator<Item = Option<&'a [u8]>> + Clone,
    equal: impl Fn(&[u8], &[u8]) -> bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (max_subcols, gran_rows) = limits;
    unsafe {
        sift_pg_base::guard::run_ffi(err, || {
            let mut rows = DynBuilder::new(DynConfig {
                max_subcols: u32::try_from(max_subcols).unwrap_or(0),
                granule_rows: u32::try_from(gran_rows).ok().filter(|&rows| rows > 0).unwrap_or(64),
                ..DynConfig::default()
            });
            for row in batch.clone() {
                rows.add_jsonb(row.map(JsonbContainer::parse).transpose()?.as_ref())?;
            }
            let wire = rows.finish().serialize_with_host(&CAbiHost);
            let part = DynPart::deserialize_with_host(&wire, &CAbiHost)?;
            let st = part.stats();
            let mut reconstructed_ok = true;
            for (i, original) in batch.enumerate().filter_map(|(i, row)| Some((i, row?))) {
                reconstructed_ok &= part.reconstruct_jsonb(i as u32)?.is_some_and(|got| equal(original, &got));
            }
            let (mut zone_pruned, mut skip_pruned) = (0usize, 0usize);
            let subcol = part.find_subcol(probe.key);
            for zone in (0..st.ngranules).filter_map(|g| part.subcol_zone(subcol?, g)) {
                zone_pruned += usize::from(!zone.may_hold_range(probe.lo, probe.hi));
                let skipped =
                    !zone.may_hold_i64(probe.val) || (!probe.text.is_empty() && !zone.may_hold_str(probe.text));
                skip_pruned += usize::from(skipped);
            }
            let vals = [
                st.n_distinct_keys as usize,
                st.n_subcols as usize,
                st.mixed_type_subcols as usize,
                st.blob_values as usize,
                st.raw_input_bytes as usize,
                st.subcol_bytes as usize,
                st.residual_bytes as usize,
                wire.len(),
                usize::from(reconstructed_ok),
                zone_pruned,
                skip_pruned,
            ];
            sift_cpg_srf_put(&*rsi.as_ptr(), &vals, &[false; 11])
        })
    }
}
