use crate::f2::scope::common::{Datum, Oid, SCOPE_LOOKUP_MAX_KEYS, ScopeAggAccC};
use crate::scope::exec::run::abi::CSiftScopeDimExt;
use crate::scope::exec::run::exec::{emit_lookup_bucket, emit_zero_row};
use crate::scope::exec::run::pg::{
    child_next, css_meta, cstring_to_text, datum_copy, init_and_eval_expr, list_nth, list_str, output_attrs,
    scope_dict_text, slot_col, type_ops,
};
use crate::scope::exec::run::time_member::read_member;
use crate::scope::exec::views::SpecView;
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
    ops: Option<super::pg::GroupOps>,
}

/// The rows of the lookup relation that is read now.
pub(crate) struct LookupSource {
    plan: *mut sift_pg_sys::pg::PlanState,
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
    text: Option<super::pg::GroupOps>,
    groups: Vec<LookupGrpType>,
    next_expr: i32,
    pub(crate) budget: usize,
}

impl LookupHost {
    /// # Safety
    /// `css` is the running scan and `spec` its scope; both and the current memory context outlive the result.
    pub(crate) unsafe fn new(css: &mut sift_abi::PgCustomScanState, spec: &CScopeSpec) -> Result<Self, SiftError> {
        let css_p = ptr::from_mut(css);
        // SAFETY: the caller's promise about both is passed on.
        unsafe {
            let cm = css_meta(css);
            let layout = crate::scope::exec::run::abi::scope_input_layout(spec, cm.nps, cm.nexprs);
            let (text, _, _) = type_ops(TEXTOID)?;
            Ok(Self {
                memory: PgMemCtx::growing(McxtRef::from_raw(ptr::null_mut()), c"sift agg scope lookup")?,
                css: css_p,
                spec,
                first_plan: layout.ps_lookups.0,
                text,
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
        let spec = SpecView::new(self.spec());
        let n = spec.nmap_active.max(0) as usize;
        // SAFETY: the list holds the map measures of the scope, whose third item is their key.
        unsafe {
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let entries = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(
                spec.lists().map_measures.map_or(ptr::null(), |m| ptr::from_ref(m).cast()),
            )
            .take(n);
            let text = |entry: *mut c_void| {
                let s = list_str(&*entry.cast::<sift_abi::PgList>(), 2);
                cstring_to_text(s)
            };
            entries.map(text).collect()
        }
    }

    /// Opens lookup relation `k`; `None` when its keys cannot be compared here.
    pub(crate) fn open(&self, k: usize) -> Result<Option<LookupSource>, SiftError> {
        // SAFETY: the scope has a plan and a description for each of its lookup relations.
        unsafe {
            let lk = &SpecView::new(self.spec()).lookup_joins()[k];
            let plan = list_nth(css_meta(&*self.css).ps_list.cast(), self.first_plan + k as i32)
                .cast::<sift_pg_sys::pg::PlanState>();
            let nout = lk.nout.max(0) as usize;
            let mut source = LookupSource { plan, out_len: vec![0; nout], out_byval: vec![false; nout] };
            let natts = output_attrs(&mut *plan, lk.nkeys, &mut source.out_len, &mut source.out_byval)?;
            let is_text = |kind| kind != SCOPE_LKEY_DIM_INT && kind != SCOPE_LKEY_MEMBER;
            let compares =
                self.text.is_some() || !lk.keys[..lk.nkeys.max(0) as usize].iter().any(|key| is_text(key.kind));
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
            let lk = &SpecView::new(sp).lookup_joins()[k];
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let Some(slot) = child_next(&mut *source.plan)? else {
                return Ok(LookupRead::End);
            };
            let (mut row, mut attno) = (LookupRow::default(), 0);
            let mut column = || {
                attno += 1;
                slot_col(slot, attno)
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
                        named = named || self.text_eq(key.coll, value, name)?;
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
            for lg in SpecView::new(sp).lookup_groups() {
                let (ops, typlen, typbyval) = type_ops(lg.r#type)?;
                if lg.is_key && ops.is_none() {
                    return Ok(false);
                }
                self.groups.push(LookupGrpType { coll: lg.coll, typlen, typbyval, ops });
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
            let cm = css_meta(&*self.css);
            let _cx = PgMcxtGuard::switch(self.memory.mcxt().as_ptr());
            let expr = list_nth(cm.expr_list.cast(), at);
            let (value, isnull, _) = init_and_eval_expr(
                cm.ps.cast::<sift_pg_sys::pg::PlanState>().as_mut(),
                &*expr.cast(),
                cm.ec.cast::<sift_abi::PgExprContext>().as_mut(),
            )?;
            let g = &self.groups[s];
            Ok((if isnull { 0 } else { datum_copy(value, g.typbyval, g.typlen)?.0 }, isnull))
        }
    }

    fn text_ops(&self) -> Result<&super::pg::GroupOps, SiftError> {
        self.text.as_ref().ok_or_else(|| SiftError::invariant("missing text operators"))
    }

    fn group_ops(&self, s: usize) -> Result<&super::pg::GroupOps, SiftError> {
        self.groups[s].ops.as_ref().ok_or_else(|| SiftError::invariant("missing group operators"))
    }

    /// # Safety
    /// `v` is a text.
    pub(crate) unsafe fn text_hash(&self, coll: Oid, v: Datum) -> Result<u32, SiftError> {
        // SAFETY: the function hashes texts.
        unsafe { self.text_ops()?.hash(coll, v) }
    }

    /// # Safety
    /// `a` and `b` are texts.
    pub(crate) unsafe fn text_eq(&self, coll: Oid, a: Datum, b: Datum) -> Result<bool, SiftError> {
        // SAFETY: the function compares texts.
        unsafe { self.text_ops()?.equal(coll, a, b) }
    }

    /// # Safety
    /// `v` is a value of the type of group `s`.
    pub(crate) unsafe fn group_hash(&self, s: usize, v: Datum) -> Result<u32, SiftError> {
        // SAFETY: the function hashes values of this type.
        unsafe { self.group_ops(s)?.hash(self.groups[s].coll, v) }
    }

    /// # Safety
    /// `a` and `b` are values of the type of group `s`.
    pub(crate) unsafe fn group_eq(&self, s: usize, a: Datum, b: Datum) -> Result<bool, SiftError> {
        // SAFETY: the function compares values of this type.
        unsafe { self.group_ops(s)?.equal(self.groups[s].coll, a, b) }
    }
}

pub(crate) unsafe fn pg_lookup_dict_text(sc: &ScopeHandle, code: u32) -> Result<Option<Datum>, SiftError> {
    unsafe { scope_dict_text(sc.meta(), code) }
}

pub(crate) unsafe fn pg_lookup_emit_zero(
    sp: &CScopeSpec,
    key: Datum,
    arg: &mut sift_abi::PgCustomScanState,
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
    dv: &[Datum],
    dn: &[bool],
    lv: &[Datum],
    ln: &[bool],
    aggs: &[ScopeAggAccC],
    arg: &mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe {
        emit_lookup_bucket(arg, sp, ext, key, grain, float_meas, grp_rep, bucket, member_id, dv, dn, lv, ln, aggs)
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
