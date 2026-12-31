use crate::f2::scope::common::{Datum, Oid, SCOPE_LOOKUP_MAX_KEYS, ScopeAggAccC};
use crate::scope::exec::run::abi::CSiftScopeDimExt;
use crate::scope::exec::run::exec::{emit_lookup_bucket, emit_zero_row};
use crate::scope::exec::run::pg::{
    child_next, css_meta, cstring_to_text, datum_copy, eq2_coll, hash1_coll, init_and_eval_expr, list_nth, list_str,
    output_attrs, scope_dict_text, slot_col, type_ops,
};
use crate::scope::exec::run::time_member::read_member;
use crate::scope::store::structs::ScopeHandle;
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC};
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::TEXTOID;
use sift_f2_agg::scope::merge_lookup::{SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY, SCOPE_LKEY_MEMBER};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgMcxtGuard, PgMemCtx};

#[derive(Debug)]
struct LookupGrpType {
    coll: Oid,
    typlen: i16,
    typbyval: bool,
    eq: *mut c_void,
    hash: *mut c_void,
}

/// The rows of the lookup relation that is read now.
pub(crate) struct LookupSource {
    plan: *mut c_void,
    out_len: Vec<i16>,
    out_byval: Vec<bool>,
}

/// One row of a lookup relation: its keys as numbers or texts, and the values it gives.
#[derive(Debug, Default)]
pub(crate) struct LookupRow {
    pub(crate) ints: [i64; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) texts: [Datum; SCOPE_LOOKUP_MAX_KEYS],
    pub(crate) vals: Vec<Datum>,
    pub(crate) nulls: Vec<bool>,
}

pub(crate) enum LookupRead {
    Row(LookupRow),
    /// A row that no scope row can join.
    Skipped,
    End,
    /// The values do not fit the budget or the keys.
    Unusable,
}

/// The lookup relations of a scope at the server: memory for their values and the functions of their types.
#[derive(Debug)]
pub(crate) struct LookupHost {
    memory: PgMemCtx<'static>,
    css: *mut sift_abi::PgCustomScanState,
    spec: *const CScopeSpec,
    first_plan: i32,
    text_eq: *mut c_void,
    text_hash: *mut c_void,
    text_ok: bool,
    groups: Vec<LookupGrpType>,
    next_expr: i32,
    pub(crate) budget: usize,
}

impl LookupHost {
    /// # Safety
    /// `css` is the running scan and `spec` its scope; both and the current memory context outlive the result.
    pub(crate) unsafe fn new(
        css: *mut sift_abi::PgCustomScanState,
        spec: *const CScopeSpec,
    ) -> Result<Self, SiftError> {
        // SAFETY: the caller's promise about both is passed on.
        unsafe {
            let cm = css_meta(css);
            let layout = crate::scope::exec::run::abi::scope_input_layout(&*spec, cm.nps, cm.nexprs);
            let (text_eq, text_hash, _, _, text_ok) = type_ops(TEXTOID)?;
            Ok(Self {
                memory: PgMemCtx::growing(McxtRef::from_raw(ptr::null_mut()), c"sift agg scope lookup")?,
                css,
                spec,
                first_plan: layout.ps_lookups.0,
                text_eq,
                text_hash,
                text_ok,
                groups: Vec::new(),
                next_expr: layout.expr_lookup_nulls.0,
                budget: crate::c::sift_host_mem_budget_bytes(0, 1, 2),
            })
        }
    }

    fn spec(&self) -> &CScopeSpec {
        // SAFETY: `new` was promised that the scope outlives this value.
        unsafe { &*self.spec }
    }

    /// The names of the map keys that the scope reads, as texts.
    pub(crate) fn map_keys(&self) -> Result<Vec<Datum>, SiftError> {
        let n = self.spec().nmap_active.max(0) as usize;
        // SAFETY: the list holds the map measures of the scope, whose third item is their key.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let entries = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(self.spec().map_meas.cast()).take(n);
            let text = |entry: *mut c_void| {
                let (s, len) = list_str(entry.cast(), 2);
                cstring_to_text(s, len as i32)
            };
            entries.map(text).collect()
        }
    }

    /// Opens lookup relation `k`; `None` when its keys cannot be compared here.
    pub(crate) fn open(&self, k: usize) -> Result<Option<LookupSource>, SiftError> {
        // SAFETY: the scope has a plan and a description for each of its lookup relations.
        unsafe {
            let lk = &*self.spec().lookups.add(k);
            let plan = list_nth(css_meta(self.css).ps_list.cast(), self.first_plan + k as i32);
            let nout = lk.nout.max(0) as usize;
            let mut source = LookupSource { plan, out_len: vec![0; nout], out_byval: vec![false; nout] };
            let natts = output_attrs(plan.cast(), lk.nkeys, &mut source.out_len, &mut source.out_byval)?;
            let is_text = |kind| kind != SCOPE_LKEY_DIM_INT && kind != SCOPE_LKEY_MEMBER;
            let compares = self.text_ok || !lk.keys[..lk.nkeys.max(0) as usize].iter().any(|key| is_text(key.kind));
            Ok((natts >= lk.nkeys + lk.nout && compares).then_some(source))
        }
    }

    fn copy(&self, value: Datum, byval: bool, len: i16, used: &mut usize) -> Result<Option<Datum>, SiftError> {
        // SAFETY: the callers pass a value of a column with this layout.
        let (copied, bytes) = unsafe { datum_copy(value, byval, len)? };
        let bytes = if byval { 0 } else { bytes };
        if *used + bytes > self.budget {
            return Ok(None);
        }
        *used += bytes;
        Ok(Some(copied))
    }

    /// The next row of lookup relation `k`; the memory of its values is added to `used`.
    pub(crate) fn next_row(
        &self,
        source: &LookupSource,
        k: usize,
        map_keys: &[Datum],
        used: &mut usize,
    ) -> Result<LookupRead, SiftError> {
        // SAFETY: `source` was opened for relation `k`, so that its rows have the columns of the description.
        unsafe {
            let sp = self.spec();
            let lk = &*sp.lookups.add(k);
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let slot = child_next(source.plan)?;
            if slot.is_null() {
                return Ok(LookupRead::End);
            }
            let (mut row, mut attno) = (LookupRow::default(), 0);
            let mut column = || {
                attno += 1;
                slot_col(slot.cast(), attno)
            };
            for (j, key) in lk.keys[..lk.nkeys.max(0) as usize].iter().enumerate() {
                let (value, isnull, typid, _, _) = column()?;
                if isnull {
                    return Ok(LookupRead::Skipped);
                }
                if key.kind == SCOPE_LKEY_DIM_INT || key.kind == SCOPE_LKEY_MEMBER {
                    if !crate::host::sift_col_int_datum(typid, value, &mut row.ints[j]) {
                        return Ok(LookupRead::Unusable);
                    }
                    continue;
                }
                if key.kind == SCOPE_LKEY_MAP_KEY && sp.map_each {
                    let mut named = false;
                    for &name in map_keys {
                        named = named || eq2_coll(self.text_eq, key.coll, value, name)?;
                    }
                    if !named {
                        return Ok(LookupRead::Skipped);
                    }
                }
                let Some(text) = self.copy(value, false, -1, used)? else { return Ok(LookupRead::Unusable) };
                row.texts[j] = text;
            }
            for (&byval, &len) in source.out_byval.iter().zip(&source.out_len) {
                let (value, isnull, _, _, _) = column()?;
                let value = if isnull { Some(0) } else { self.copy(value, byval, len, used)? };
                let Some(value) = value else { return Ok(LookupRead::Unusable) };
                row.vals.push(value);
                row.nulls.push(isnull);
            }
            Ok(LookupRead::Row(row))
        }
    }

    /// Looks up the types of the groups that lookups give; false when a key of them cannot be hashed.
    pub(crate) fn load_groups(&mut self) -> Result<bool, SiftError> {
        // SAFETY: the scope describes as many groups as it counts; their types are looked up in the catalog.
        unsafe {
            let sp = &*self.spec;
            for lg in sift_pg_base::guard::opt_slice(sp.lookup_groups, sp.nlookup_groups.max(0) as usize) {
                let (eq, hash, typlen, typbyval, ok) = type_ops(lg.r#type)?;
                if lg.is_key && !ok {
                    return Ok(false);
                }
                self.groups.push(LookupGrpType { coll: lg.coll, typlen, typbyval, eq, hash });
            }
        }
        Ok(true)
    }

    /// The value that group `s` has for a scope row without a lookup row: the next of the expressions for it.
    pub(crate) fn next_null_value(&mut self, s: usize) -> Result<(Datum, bool), SiftError> {
        let at = self.next_expr;
        self.next_expr += 1;
        // SAFETY: the plan has one expression for each group and call, in this order.
        unsafe {
            let cm = css_meta(self.css);
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let expr = list_nth(cm.expr_list.cast(), at);
            let (value, isnull, _) = init_and_eval_expr(cm.ps.cast(), expr.cast(), cm.ec)?;
            let g = &self.groups[s];
            Ok((if isnull { 0 } else { datum_copy(value, g.typbyval, g.typlen)?.0 }, isnull))
        }
    }

    /// # Safety
    /// `v` is a text.
    pub(crate) unsafe fn text_hash(&self, coll: Oid, v: Datum) -> Result<u32, SiftError> {
        // SAFETY: the function hashes texts.
        unsafe { hash1_coll(self.text_hash, coll, v) }
    }

    /// # Safety
    /// `a` and `b` are texts.
    pub(crate) unsafe fn text_eq(&self, coll: Oid, a: Datum, b: Datum) -> Result<bool, SiftError> {
        // SAFETY: the function compares texts.
        unsafe { eq2_coll(self.text_eq, coll, a, b) }
    }

    /// # Safety
    /// `v` is a value of the type of group `s`.
    pub(crate) unsafe fn group_hash(&self, s: usize, v: Datum) -> Result<u32, SiftError> {
        // SAFETY: the function hashes values of this type.
        unsafe { hash1_coll(self.groups[s].hash, self.groups[s].coll, v) }
    }

    /// # Safety
    /// `a` and `b` are values of the type of group `s`.
    pub(crate) unsafe fn group_eq(&self, s: usize, a: Datum, b: Datum) -> Result<bool, SiftError> {
        // SAFETY: the function compares values of this type.
        unsafe { eq2_coll(self.groups[s].eq, self.groups[s].coll, a, b) }
    }
}

pub(crate) unsafe fn pg_lookup_dict_text(sc: &ScopeHandle, code: u32) -> Result<Option<Datum>, SiftError> {
    unsafe { scope_dict_text(sc.meta(), code) }
}

pub(crate) unsafe fn pg_lookup_emit_zero(
    sp: &CScopeSpec,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe { emit_zero_row(arg, sp, key, false) }
}

pub(crate) unsafe fn pg_lookup_emit_bucket(
    sp: &CScopeSpec,
    ext: Option<&CSiftScopeDimExt>,
    key: Datum,
    grain: u32,
    float_meas: SiftMeasMaskC,
    grp_rep: i32,
    bucket: i32,
    member_id: i64,
    dv: *const Datum,
    dn: *const bool,
    lv: *const Datum,
    ln: *const bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe {
        let dv_sl = crate::guard::opt_slice(dv, sp.ngroup_dims.max(0) as usize);
        let dn_sl = crate::guard::opt_slice(dn, sp.ngroup_dims.max(0) as usize);
        let lv_sl = crate::guard::opt_slice(lv, sp.nlookup_groups.max(0) as usize);
        let ln_sl = crate::guard::opt_slice(ln, sp.nlookup_groups.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);
        emit_lookup_bucket(
            arg, sp, ext, key, grain, float_meas, grp_rep, bucket, member_id, dv_sl, dn_sl, lv_sl, ln_sl, aggs_sl,
        )
    }
}

pub(crate) unsafe fn pg_scope_read_member_cb(
    sc: &ScopeHandle,
    sp: &CScopeSpec,
    grain: u32,
    w: &ScopeMonthWindowC,
    key: i64,
    filter_members: Option<&[i64]>,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: &mut Option<&'static core::ffi::CStr>,
    cb: &mut impl FnMut(&SiftScopeCubeAccC, i64, i32) -> Result<(), SiftError>,
) -> Result<bool, SiftError> {
    unsafe {
        let (mut kr, mut inex) = (*keys_read, *inexact);
        let res = read_member(sc, sp, grain, w, key, filter_members, None, None, &mut kr, &mut inex, fallback, cb);
        *keys_read = kr;
        *inexact |= inex;
        res
    }
}
