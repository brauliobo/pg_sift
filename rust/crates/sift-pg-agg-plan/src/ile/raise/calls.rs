//! Whether a function call may raise. A SQL function of the user is judged by its body.

use super::names::Scope;
use super::{Found, Item, Query, RaiseWalk, support};
use crate::ile::bounds::Facts;
use crate::ile::{leaf, native};
use crate::ile_pg_entry;
use crate::plan::node::RECORDOID;
use crate::plan::node::misc::lookup_builtin_proc;
use core::ptr;
use sift_abi::PgNode;
use sift_abi::pg::{BOOLOID, FIRST_NORMAL_OID};
use sift_agg_vexpr::agg_root::{BUILTIN_ALWAYS_RAISES, BUILTIN_NEVER_RAISES};
use sift_host::SiftError;
use sift_host::pg_consts::{F_JSONB_BUILD_ARRAY_ANY, F_JSONB_BUILD_OBJECT_ANY};
use sift_pg_base::pg::borrow::PgListRef;
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_sys::Node;
use sift_pg_sys::pg as sys;

const F_JSON_BUILD_ARRAY_ANY: u32 = 3198;
const F_JSON_BUILD_OBJECT_ANY: u32 = 3200;
const MAX_INLINE_DEPTH: usize = 8;
const IMMUTABLE: u64 = 0;
const VOLATILE: u64 = 2;

type List<'a> = PgListRef<'a, Node>;

#[derive(Clone, Copy, Debug)]
pub(super) struct Call<'a> {
    pub function: u32,
    pub args: List<'a>,
    pub result: u32,
    collation: u32,
    pub input_collation: u32,
    inlinable: bool,
    /// PostgreSQL computes the call for each row even when all arguments are constants.
    unfolded: bool,
}

impl<'a> Call<'a> {
    pub(super) fn of(node: Item<'a>) -> Result<Option<Self>, SiftError> {
        if let Some(call) = node.cast::<sys::FuncExpr>() {
            return Ok(Some(Self {
                function: call.funcid(),
                args: call.args(),
                result: call.funcresulttype(),
                collation: call.funccollid(),
                input_collation: call.inputcollid(),
                inlinable: !call.funcvariadic(),
                unfolded: false,
            }));
        }
        if let Some(call) = node.cast::<sys::ScalarArrayOpExpr>() {
            return Ok(Some(Self {
                function: exprs::function_of(call.opno(), call.opfuncid())?,
                args: call.args(),
                result: BOOLOID,
                collation: 0,
                input_collation: call.inputcollid(),
                inlinable: false,
                unfolded: false,
            }));
        }
        let Some((kind, call)) = node.operator() else { return Ok(None) };
        let (result, collation) =
            if kind == OperatorKind::Call { (call.opresulttype(), call.opcollid()) } else { (BOOLOID, 0) };
        Ok(Some(Self {
            function: exprs::function_of(call.opno(), call.opfuncid())?,
            args: call.args(),
            result,
            collation,
            input_collation: call.inputcollid(),
            inlinable: true,
            unfolded: false,
        }))
    }
    fn has_constant_args(&self) -> bool {
        self.args.iter().all(|arg| arg.is_some_and(|arg| arg.cast::<sys::Const>().is_some()))
    }
}

/// # Safety
/// `work` points to a live `F`.
unsafe extern "C" fn run<F: FnMut() -> Result<(), SiftError>>(work: *mut PgNode) {
    // SAFETY: the caller gives the closure of `in_subtransaction`.
    ile_pg_entry!((), { unsafe { (*work.cast::<F>())() } })
}
/// `None` when `work` fails, which rolls back what it did.
fn in_subtransaction<R, F: FnMut() -> Result<R, SiftError>>(mut work: F) -> Result<Option<R>, SiftError> {
    fn start<F: FnMut() -> Result<(), SiftError>>(mut work: F) -> Found {
        native::subtransaction_bool(run::<F> as *const () as *mut PgNode, (&raw mut work).cast())
    }
    let mut result = None;
    let failed = start(|| {
        result = Some(work()?);
        Ok(())
    })?;
    Ok(result.filter(|_| !failed))
}

impl<'a> RaiseWalk<'a> {
    /// As [`Self::call_raises`] for a function that PostgreSQL calls for an operator, never inlined or folded.
    pub(in crate::ile) fn support_raises(
        &mut self,
        function: u32,
        args: List<'a>,
        result: u32,
        input_collation: u32,
    ) -> Found {
        let call = Call { function, args, result, collation: 0, input_collation, inlinable: false, unfolded: true };
        Ok(function == 0 || self.call_raises(&call)?)
    }

    pub(super) fn call_raises(&mut self, call: &Call<'a>) -> Found {
        if call.function < FIRST_NORMAL_OID {
            return self.builtin_raises(call);
        }
        if self.folds_to_const(call)? || self.is_quiet_text_search(call)? {
            return Ok(false);
        }
        if native::catalog_raw()?[2] == u64::from(call.function) {
            return Ok(!call.inlinable || self.scope()?.call_raises("json_build_object", "json_build_object", call)?);
        }
        self.user_call_raises(call)
    }

    fn visible_queries(&self) -> &[Query<'a>] {
        if self.flags.virtual_top && self.queries.len() == 1 { &[] } else { &self.queries }
    }
    fn scope(&self) -> Result<Scope<'a>, SiftError> {
        let queries = self.visible_queries();
        let nodes: Vec<_> = queries.iter().map(|query| query.node()).collect();
        Ok(Scope {
            facts: Facts {
                quals: self.quals.filter(|_| self.active.is_empty() && self.queries.len() == self.base_queries),
                entries: queries.last().map_or(PgListRef::NIL, |query| query.rtable()),
                queries: exprs::list_of(&nodes)?,
            },
            ignore_bc_trunc: self.flags.ignore_bc_trunc,
        })
    }

    fn is_quiet_text_search(&self, call: &Call<'a>) -> Found {
        let query = self.visible_queries().last().map_or(ptr::null_mut(), |query| query.as_ptr().cast());
        native::setting_bool(3, u64::from(call.function), call.args.as_ptr().cast(), query)
    }

    fn builtin_raises(&self, call: &Call<'a>) -> Found {
        if !call.inlinable
            && matches!(
                call.function,
                F_JSON_BUILD_OBJECT_ANY | F_JSONB_BUILD_OBJECT_ANY | F_JSON_BUILD_ARRAY_ANY | F_JSONB_BUILD_ARRAY_ANY
            )
        {
            return Ok(true);
        }
        let known = lookup_builtin_proc(call.function)?;
        let is_quiet_volatile = known.vol_quiet_noargs && call.args.is_empty();
        if self.flags.unrun
            && ((known.provolatile == b'v' && !is_quiet_volatile)
                || (self.flags.unplanned && support::is_unplanned_constant(call.function, call.args)?))
        {
            return Ok(true);
        }
        let folds = !call.unfolded
            && self.in_body == 0
            && !self.flags.unplanned
            && known.provolatile == b'i'
            && !known.proretset
            && ![call.result, known.prorettype].contains(&RECORDOID);
        if folds && call.has_constant_args() {
            return Ok(false);
        }
        match known.cls {
            BUILTIN_NEVER_RAISES => Ok(support::is_user_range(call.result)? || support::compares_user_type(call.args)?),
            BUILTIN_ALWAYS_RAISES => Ok(true),
            _ => {
                let known = crate::plan::node::ca::procedure(call.function)?;
                self.scope()?.call_raises(&known.name, &known.source, call)
            }
        }
    }

    fn folds_to_const(&self, call: &Call<'a>) -> Found {
        Ok(!call.unfolded
            && self.in_body == 0
            && !self.flags.unplanned
            && call.result != RECORDOID
            && call.has_constant_args()
            && leaf::volatility(call.function)? == IMMUTABLE
            && !native::catalog_check_bool(5, u64::from(call.function))?
            && native::catalog_check(6, u64::from(call.function))? != u64::from(RECORDOID))
    }

    fn user_call_raises(&mut self, call: &Call<'a>) -> Found {
        let function = u64::from(call.function);
        if !call.inlinable
            || (self.flags.unrun && leaf::volatility(call.function)? == VOLATILE)
            || (call.args.is_empty() && leaf::volatility(call.function)? == IMMUTABLE)
            || native::type_info_bool(7, u64::from(call.result))?
            || self.active.len() == MAX_INLINE_DEPTH
            || self.active.contains(&call.function)
            || !native::populated_bool(2, function, call.args.len() as u64)?
        {
            return Ok(true);
        }
        exprs::check_stack()?;
        self.active.push(call.function);
        let raises = if self.active.len() > 1 {
            self.body_raises(call)
        } else if sift_pg_base::pg::xact::in_parallel_mode() {
            Ok(true)
        } else {
            let before = self.clone();
            in_subtransaction(|| self.body_raises(call)).map(|raises| {
                raises.unwrap_or_else(|| {
                    *self = before;
                    true
                })
            })
        };
        self.active.pop();
        raises
    }

    fn body_raises(&mut self, call: &Call<'a>) -> Found {
        let (mut args, mut params) = (Vec::with_capacity(call.args.len()), 0);
        for arg in call.args.iter().flatten() {
            args.push(if arg.cast::<sys::Const>().is_some() {
                exprs::copy(arg)?
            } else {
                params += 1;
                exprs::parameter_for(arg, params)?
            });
        }
        let args = exprs::list_of(&args)?;
        let inlined = exprs::call(call.function, call.result, args, call.collation, call.input_collation)?;
        let body = exprs::folded(inlined.node())?;
        if body.cast::<sys::FuncExpr>().is_none_or(|kept| kept.funcid() != call.function) {
            return self.raises(body);
        }
        // SAFETY: the call gives a new list of queries.
        let queries =
            unsafe { PgListRef::<Node>::from_raw(native::body_ptr(inlined.as_ptr().cast())?.cast_const().cast()) };
        let Some(last) = queries.of::<sys::Query>().last() else { return Ok(true) };
        self.in_body += 1;
        for query in queries.iter().flatten() {
            if self.raises(query)? {
                self.in_body -= 1;
                return Ok(true);
            }
        }
        self.in_body -= 1;
        let returns = if last.target_list().len() == 1 { exprs::type_of(super::first_output(last))? } else { 0 };
        Ok(returns != call.result)
    }
}
