use crate::guard::call_host;
use crate::plan::join::pg::u64_p;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::externs;
type Ptr = *mut sift_abi::PgNode;
type LeafOutput = [u64; 8];

pub(super) trait HostWord {
    fn word(self) -> u64;
}
impl HostWord for u64 {
    fn word(self) -> u64 {
        self
    }
}
impl<T> HostWord for *const T {
    fn word(self) -> u64 {
        self.expose_provenance() as u64
    }
}
impl<T> HostWord for *mut T {
    fn word(self) -> u64 {
        self.expose_provenance() as u64
    }
}

macro_rules! leaf {
    ($ffi:ident($($arg:ident: $ty:ident),*) $(, $err:ident)?; $($name:ident -> $result:ty = |$out:ident| $value:expr);*) => {
        unsafe extern "C" {
            pub(super) fn $ffi($($arg: $ty,)* out: *mut u64 $(, $err: *mut SiftErrBuf)?) -> SiftStatus;
        }
        leaf!(@wrap ($ffi, ($($arg: $ty),*) $(, $err)?) $($name -> $result = |$out| $value);*);
    };
    (@accept u64) => { impl HostWord };
    (@accept $ty:ident) => { $ty };
    (@pass $arg:ident u64) => { $arg.word() };
    (@pass $arg:ident $ty:ident) => { $arg };
    (@wrap $spec:tt $($name:ident -> $result:ty = |$out:ident| $value:expr);*) => {
        $(leaf!(@one $spec $name -> $result = |$out| $value);)*
    };
    (@one ($ffi:ident, ($($arg:ident: $ty:ident),*), $err:ident) $name:ident -> $result:ty = |$out:ident| $value:expr) => {
        #[inline(never)]
        pub(super) fn $name($($arg: leaf!(@accept $ty)),*) -> Result<$result, SiftError> {
            let mut $out = [0u64; 8];
            call_host(|$err| unsafe {
                $ffi($(leaf!(@pass $arg $ty),)* $out.as_mut_ptr(), $err)
            })?;
            Ok($value)
        }
    };
    (@one ($ffi:ident, ($($arg:ident: $ty:ident),*)) $name:ident -> $result:ty = |$out:ident| $value:expr) => {
        #[inline]
        pub(super) fn $name($($arg: leaf!(@accept $ty)),*) -> Result<$result, SiftError> {
            let mut $out = [0u64; 8];
            let _st = unsafe { $ffi($(leaf!(@pass $arg $ty),)* $out.as_mut_ptr()) };
            Ok($value)
        }
    };
}

leaf!(sift_ile_alloc(arg0: Ptr, arg1: u64, arg2: bool), err; alloc_ptr -> Ptr = |out| out[0] as Ptr);
#[inline]
pub(crate) fn append_ptr(arg0: Ptr, arg1: Ptr) -> Result<Ptr, SiftError> {
    // SAFETY: `arg0` is a PG `List*` (or null) and `arg1` is a list element pointer.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_base::pg::server::lappend(arg0.cast(), arg1.cast()).cast()
        })
    }
}
leaf!(sift_ile_append_int(arg0: Ptr, arg1: u64), err; append_int_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_append_oid(arg0: Ptr, arg1: u64), err; append_oid_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_array(arg0: u64), err; array_raw -> LeafOutput = |out| out);
leaf!(sift_ile_array_items(arg0: Ptr), err; array_items_raw -> LeafOutput = |out| out);
leaf!(sift_ile_attname(arg0: Ptr, arg1: u64); attname -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_attributes(arg0: Ptr, arg1: u64, arg2: Ptr), err; attributes_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_atttype(arg0: u64, arg1: u64), err; atttype_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_bind(arg0: u64, arg1: Ptr, arg2: u64, arg3: u64, arg4: u64, arg5: Ptr, arg6: Ptr), err;
    bind -> u64 = |out| out[0];
    bind_bool -> bool = |out| out[0] != 0
);
leaf!(sift_ile_bitmap(arg0: u64, arg1: u64, arg2: u64), err; bitmap_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_body(arg0: Ptr), err; body_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_boolean(arg0: u64, arg1: Ptr), err; boolean_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_bytes(arg0: Ptr), err; bytes_raw -> LeafOutput = |out| out);
leaf!(sift_ile_callback(arg0: Ptr, arg1: Ptr), err; callback -> u64 = |out| out[0]);
leaf!(sift_ile_card(arg0: Ptr, arg1: u64); card_raw -> LeafOutput = |out| out);
leaf!(sift_ile_catalog(), err; catalog_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_catalog_check(arg0: u64, arg1: u64), err;
    catalog_check -> u64 = |out| out[0];
    catalog_check_bool -> bool = |out| out[0] != 0
);
leaf!(
    sift_ile_change(arg0: u64, arg1: u64, arg2: u64, arg3: u64), err;
    change -> u64 = |out| out[0];
    change_bool -> bool = |out| out[0] != 0;
    change_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_checked(arg0: u64, arg1: Ptr, arg2: Ptr, arg3: Ptr, arg4: Ptr), err;
    checked -> u64 = |out| out[0];
    checked_bool -> bool = |out| out[0] != 0;
    checked_ptr -> Ptr = |out| out[0] as Ptr;
    checked_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_children(arg0: u64), err; children_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_clauses(arg0: Ptr), err; clauses_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_close(arg0: u64, arg1: u64, arg2: u64), err;
    close -> u64 = |out| out[0];
    close_ptr -> Ptr = |out| out[0] as Ptr;
    close_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_coercion(arg0: Ptr); coercion_raw -> LeafOutput = |out| out);
leaf!(sift_ile_commute(arg0: u64); commute -> u64 = |out| out[0]);
leaf!(sift_ile_compare(function: Ptr, operand: u64, value: u64), err;);
leaf!(sift_ile_concat(arg0: Ptr, arg1: Ptr), err; concat_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_cons(arg0: Ptr, arg1: Ptr), err; cons_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_const_info(arg0: Ptr); const_info_raw -> LeafOutput = |out| out);
leaf!(sift_ile_const_string(arg0: Ptr); const_string_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_const_value(arg0: Ptr); const_value -> u64 = |out| out[0]);
leaf!(
    sift_ile_constant(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    constant_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_constants(); constants_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_copy_index(arg0: u64, arg1: u64, arg2: u64, arg3: Ptr, arg4: u64), err;
    copy_index_ptr -> Ptr = |out| out[0] as Ptr;
    copy_index_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_copy_list(arg0: Ptr), err; copy_list_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_cost(arg0: Ptr, arg1: u64, arg2: u64, arg3: u64); cost -> u64 = |out| out[0]);
leaf!(sift_ile_cost_params(); cost_params_raw -> LeafOutput = |out| out);
leaf!(sift_ile_current(); current -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_custom_scan(arg0: Ptr, arg1: Ptr, arg2: Ptr, arg3: Ptr, arg4: Ptr, arg5: u64, arg6: u64), err;
    custom_scan_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_custom_state(arg0: Ptr, arg1: u64, arg2: Ptr), err;
    custom_state -> u64 = |out| out[0];
    custom_state_ptr -> Ptr = |out| out[0] as Ptr;
    custom_state_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_dict_cost(arg0: Ptr, arg1: Ptr), err; dict_cost_f64 -> f64 = |out| f64::from_bits(out[0]));
leaf!(
    sift_ile_distinct(arg0: Ptr, arg1: Ptr, arg2: bool, arg3: bool), err;
    distinct -> u64 = |out| out[0];
    distinct_f64 -> f64 = |out| f64::from_bits(out[0])
);
leaf!(sift_ile_eligible(arg0: u64, arg1: Ptr, arg2: Ptr), err; eligible_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_equivalence(arg0: Ptr); equivalence_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_explain(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64), err;
    explain -> u64 = |out| out[0];
    explain_bool -> bool = |out| out[0] != 0;
    explain_ptr -> Ptr = |out| out[0] as Ptr;
    explain_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_expression(arg0: Ptr, arg1: u64, arg2: u64), err;
    expression -> u64 = |out| out[0];
    expression_bool -> bool = |out| out[0] != 0;
    expression_ptr -> Ptr = |out| out[0] as Ptr;
    expression_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_family(arg0: u64), err; family -> u64 = |out| out[0]);
leaf!(sift_ile_family_contains(arg0: u64, arg1: u64), err; family_contains_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_free(arg0: Ptr), err; free -> u64 = |out| out[0]);
leaf!(sift_ile_funcname(arg0: u64), err; funcname_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_function(arg0: u64, arg1: u64, arg2: Ptr, arg3: u64, arg4: u64), err;
    function_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_guc(arg0: u64, arg1: u64), err; guc -> u64 = |out| out[0]; guc_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_hash(arg0: Ptr); hash -> u64 = |out| out[0]);
leaf!(sift_ile_having(arg0: Ptr); having_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_hooks(arg0: u64, arg1: Ptr, arg2: u64, arg3: Ptr, arg4: Ptr, arg5: Ptr), err;
    hooks -> u64 = |out| out[0]
);
leaf!(sift_ile_index_info(arg0: Ptr); index_info_raw -> LeafOutput = |out| out);
leaf!(sift_ile_indexes(arg0: u64, arg1: u64, arg2: Ptr), err; indexes_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_int_key(arg0: u64, arg1: u64); int_key -> u64 = |out| out[0]);
leaf!(sift_ile_int_list(arg0: Ptr, arg1: u64), err; int_list_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_join(arg0: Ptr); join_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_join_path(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64, arg7: u64, arg8: u64), err;
    join_path -> u64 = |out| out[0];
    join_path_bool -> bool = |out| out[0] != 0;
    join_path_f64 -> f64 = |out| f64::from_bits(out[0]);
    join_path_ptr -> Ptr = |out| out[0] as Ptr;
    join_path_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_json(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    json -> u64 = |out| out[0];
    json_bool -> bool = |out| out[0] != 0;
    json_ptr -> Ptr = |out| out[0] as Ptr;
    json_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_json_key(arg0: Ptr), err; json_key_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_json_literal(arg0: Ptr, arg1: Ptr); json_literal_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_json_value(arg0: Ptr, arg1: Ptr, arg2: Ptr), err; json_value_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_json_vars(arg0: Ptr), err; json_vars_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_jsonpath(arg0: u64, arg1: Ptr, arg2: Ptr, arg3: Ptr), err;
    jsonpath -> u64 = |out| out[0];
    jsonpath_bool -> bool = |out| out[0] != 0;
    jsonpath_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_literal(arg0: Ptr, arg1: u64, arg2: u64), err;
    literal -> u64 = |out| out[0];
    literal_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_make(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: Ptr, arg7: u64, arg8: Ptr), err;
    make -> u64 = |out| out[0];
    make_ptr -> Ptr = |out| out[0] as Ptr;
    make_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_map(arg0: Ptr, arg1: u64), err; map_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_match(arg0: Ptr, arg1: Ptr), err; match_raw -> LeafOutput = |out| out);
leaf!(sift_ile_may_raise(arg0: Ptr, arg1: u64, arg2: Ptr), err; may_raise_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_member(arg0: Ptr); member_raw -> LeafOutput = |out| out);
leaf!(sift_ile_notnull(arg0: u64, arg1: u64), err; notnull_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_opcode(arg0: u64), err; opcode -> u64 = |out| out[0]; opcode_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_operand(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: Ptr), err;
    operand -> u64 = |out| out[0];
    operand_bool -> bool = |out| out[0] != 0;
    operand_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_operators(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64), err;
    operators -> u64 = |out| out[0];
    operators_ptr -> Ptr = |out| out[0] as Ptr;
    operators_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_opfamily_member(arg0: u64, arg1: u64, arg2: u64, arg3: u64), err;
    opfamily_member -> u64 = |out| out[0]
);
leaf!(sift_ile_opname(arg0: u64), err; opname_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_owned(arg0: Ptr, arg1: Ptr, arg2: Ptr, arg3: u64), err;
    owned -> u64 = |out| out[0];
    owned_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_packed(arg0: u64), err; packed_raw -> LeafOutput = |out| out);
leaf!(sift_ile_param(arg0: Ptr, arg1: Ptr, arg2: Ptr), err; param_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_parameter(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64), err;
    parameter_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_partition(arg0: Ptr, arg1: u64);
    partition_ptr -> Ptr = |out| out[0] as Ptr;
    partition_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_path(arg0: u64, arg1: Ptr, arg2: u64, arg3: u64, arg4: u64, arg5: Ptr, arg6: u64), err;
    path -> u64 = |out| out[0]
);
leaf!(sift_ile_path_cost(arg0: Ptr); path_cost_raw -> LeafOutput = |out| out);
leaf!(sift_ile_path_info(arg0: Ptr); path_info_raw -> LeafOutput = |out| out);
leaf!(sift_ile_placeholder(arg0: Ptr); placeholder_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_plain_var(arg0: Ptr); plain_var_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_planner(arg0: Ptr); planner_raw -> LeafOutput = |out| out);
leaf!(sift_ile_pop(arg0: Ptr), err; pop -> u64 = |out| out[0]);
leaf!(sift_ile_populated(arg0: u64, arg1: u64, arg2: u64), err; populated_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_predicate(arg0: u64, arg1: u64, arg2: u64), err; predicate_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_private(arg0: Ptr, arg1: Ptr), err; private_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_query_children(arg0: Ptr), err; query_children_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_rank(arg0: u64, arg1: Ptr, arg2: Ptr, arg3: u64, arg4: u64), err;
    rank_bool -> bool = |out| out[0] != 0;
    rank_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_record_types(arg0: u64, arg1: Ptr, arg2: u64), err; record_types -> u64 = |out| out[0]);
leaf!(sift_ile_regex(arg0: Ptr, arg1: u64, arg2: u64), err; regex_bool -> bool = |out| out[0] != 0);
#[inline]
pub(super) fn rel_info_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    if arg0.is_null() {
        return Ok([0u64; 8]);
    }
    // SAFETY: `arg0` is a live `RelOptInfo` passed from PostgreSQL planning hooks.
    unsafe {
        let p = arg0.cast();
        let kind = sift_pg_sys::pg_relopt_reloptkind(p);
        let par = sift_pg_sys::pg_relopt_parallel(p);
        Ok([
            u64::from(sift_pg_sys::pg_relopt_relid(p)),
            u64::from(sift_pg_sys::pg_relopt_pages(p)),
            u64::from(sift_pg_sys::pg_relopt_reltablespace(p)),
            u64::from(kind == sift_pg_sys::pg_layout().relopt_baserel) | (u64::from(par) << 1),
            sift_pg_sys::pg_relopt_tuples(p).to_bits(),
            sift_pg_sys::pg_relopt_rows(p).to_bits(),
            u64_p(sift_pg_sys::pg_relopt_baserestrictinfo(p)),
            u64_p(sift_pg_sys::pg_relopt_joininfo(p)),
        ])
    }
}
leaf!(sift_ile_rel_paths(arg0: Ptr); rel_paths_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_relation(arg0: u64, arg1: u64, arg2: u64), err;
    relation -> u64 = |out| out[0];
    relation_bool -> bool = |out| out[0] != 0;
    relation_f64 -> f64 = |out| f64::from_bits(out[0]);
    relation_ptr -> Ptr = |out| out[0] as Ptr;
    relation_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_relkind(arg0: u64), err; relkind -> u64 = |out| out[0]);
leaf!(
    sift_ile_reset(arg0: u64, arg1: u64, arg2: u64), err;
    reset -> u64 = |out| out[0];
    reset_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_restriction(arg0: Ptr); restriction_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_rls(arg0: u64, arg1: u64, arg2: u64), err;
    rls -> u64 = |out| out[0];
    rls_bool -> bool = |out| out[0] != 0
);
#[inline]
pub(super) fn rte_ptr(arg0: Ptr, arg1: impl HostWord) -> Result<Ptr, SiftError> {
    let idx = arg1.word() as usize;
    if arg0.is_null() || idx == 0 {
        return Ok(core::ptr::null_mut());
    }
    // SAFETY: `arg0` is a live `PlannerInfo` and `idx` is a valid 1-based RT index.
    unsafe {
        let p = arg0.cast();
        let rtes = sift_pg_sys::pg_planner_rtes(p);
        if !rtes.is_null() {
            return Ok((*rtes.add(idx)).cast());
        }
        let parse = sift_pg_sys::pg_planner_parse(p);
        let rtable = sift_pg_sys::pg_query_rtable(parse);
        Ok(sift_pg_sys::pg_list_nth_ptr::<sift_abi::PgNode>(rtable, idx - 1)
            .unwrap_or(core::ptr::null_mut()))
    }
}
#[inline]
pub(super) fn rte(arg0: Ptr, arg1: impl HostWord) -> Result<u64, SiftError> {
    Ok(u64_p(rte_ptr(arg0, arg1)?))
}
leaf!(
    sift_ile_scan_cost(arg0: u64, arg1: u64, arg2: Ptr, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    scan_cost -> u64 = |out| out[0];
    scan_cost_bool -> bool = |out| out[0] != 0;
    scan_cost_f64 -> f64 = |out| f64::from_bits(out[0]);
    scan_cost_ptr -> Ptr = |out| out[0] as Ptr;
    scan_cost_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_selectivity(arg0: Ptr, arg1: Ptr, arg2: u64), err;
    selectivity_f64 -> f64 = |out| f64::from_bits(out[0])
);
leaf!(sift_ile_set_cost(arg0: Ptr, arg1: u64, arg2: u64); set_cost -> u64 = |out| out[0]);
leaf!(sift_ile_set_int(arg0: Ptr, arg1: u64, arg2: u64); set_int -> u64 = |out| out[0]);
leaf!(sift_ile_setting(arg0: u64, arg1: u64, arg2: Ptr, arg3: Ptr), err; setting_bool -> bool = |out| out[0] != 0);
leaf!(
    sift_ile_slot(arg0: u64, arg1: Ptr, arg2: u64, arg3: Ptr, arg4: Ptr, arg5: u64), err;
    slot -> u64 = |out| out[0];
    slot_bool -> bool = |out| out[0] != 0;
    slot_ptr -> Ptr = |out| out[0] as Ptr;
    slot_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_state(arg0: Ptr, arg1: u64, arg2: u64, arg3: Ptr, arg4: u64), err;
    state -> u64 = |out| out[0];
    state_ptr -> Ptr = |out| out[0] as Ptr;
    state_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_step(ty: u64, window: u64, value: u64, next: u64), err;);
leaf!(
    sift_ile_store(arg0: u64, arg1: u64, arg2: u64), err;
    store_bool -> bool = |out| out[0] != 0;
    store_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_store_stats(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    store_stats -> u64 = |out| out[0];
    store_stats_bool -> bool = |out| out[0] != 0;
    store_stats_f64 -> f64 = |out| f64::from_bits(out[0]);
    store_stats_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_string(arg0: Ptr), err; string_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_string_value(arg0: Ptr); string_value_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_subtransaction(arg0: Ptr, arg1: Ptr), err; subtransaction_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_superset(arg0: u64, arg1: Ptr, arg2: Ptr), err; superset -> u64 = |out| out[0]);
leaf!(sift_ile_switch(arg0: Ptr); switch_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_text(arg0: Ptr), err; text_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_time_limits(); time_limits_raw -> LeafOutput = |out| out);
leaf!(sift_ile_timestamp(arg0: u64), err; timestamp_raw -> LeafOutput = |out| out);
leaf!(sift_ile_transitions(arg0: u64, arg1: u64, arg2: Ptr, arg3: u64), err; transitions -> u64 = |out| out[0]);
leaf!(sift_ile_type_cache(arg0: u64), err; type_cache_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_type_info(arg0: u64, arg1: u64), err;
    type_info -> u64 = |out| out[0];
    type_info_bool -> bool = |out| out[0] != 0
);
leaf!(
    sift_ile_unpack(arg0: u64, arg1: Ptr, arg2: Ptr, arg3: u64), err;
    unpack -> u64 = |out| out[0];
    unpack_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(
    sift_ile_upper(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64, arg7: u64), err;
    upper -> u64 = |out| out[0];
    upper_bool -> bool = |out| out[0] != 0;
    upper_f64 -> f64 = |out| f64::from_bits(out[0]);
    upper_ptr -> Ptr = |out| out[0] as Ptr;
    upper_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_uuid(arg0: u64), err; uuid_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_var(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64), err;
    var_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_var_att(arg0: Ptr, arg1: u64); var_att -> u64 = |out| out[0]);
leaf!(sift_ile_varnos(arg0: Ptr, arg1: Ptr), err; varnos_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_vars(arg0: Ptr), err; vars -> u64 = |out| out[0]; vars_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_visibility(arg0: u64, arg1: u64, arg2: Ptr, arg3: Ptr, arg4: Ptr, arg5: Ptr, arg6: Ptr, arg7: u64, arg8: u64, arg9: Ptr), err;
    visibility -> u64 = |out| out[0];
    visibility_bool -> bool = |out| out[0] != 0;
    visibility_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_width(arg0: u64, arg1: u64), err; width -> u64 = |out| out[0]);
leaf!(sift_ile_worker_count(arg0: Ptr, arg1: u64), err; worker_count -> u64 = |out| out[0]);

macro_rules! scalar {
    ($name:ident($($arg:ident: $ty:ty),*) -> $result:ty, $ffi:ident($($value:expr => $input:ty),*) -> $ret:ty, |$v:ident| $convert:expr) => {
        pub(super) fn $name($($arg: $ty),*) -> Result<$result, SiftError> {
            unsafe extern "C" {
                fn $ffi($($arg: $input),*) -> $ret;
            }
            let $v = unsafe { $ffi($($value),*) };
            Ok($convert)
        }
    };
}
scalar!(examine_rtes() -> u64, sift_ile_examine_rtes() -> u64, |flags| flags);
scalar!(skip_subqueries() -> u64, sift_ile_skip_subqueries() -> u64, |flags| flags);
scalar!(skip_join_aliases() -> u64, sift_ile_skip_join_aliases() -> u64, |flags| flags);
scalar!(levels_up(node: u64) -> u64, sift_ile_levels_up(node as Ptr => *const sift_abi::PgNode) -> u32, |n| u64::from(n));
scalar!(nulling_rels(node: u64) -> u64, sift_ile_nulling_rels(node as Ptr => *const sift_abi::PgNode) -> *const sift_abi::PgNode, |p| u64_p(p));
scalar!(rebase_var(node: u64) -> u64, sift_ile_rebase_var(node as Ptr => Ptr) -> (), |_done| 0);
scalar!(rte_alias(node: u64) -> Ptr, sift_ile_rte_alias(node as Ptr => *const sift_abi::PgNode) -> *const core::ffi::c_char, |p| p as Ptr);

pub(super) fn clamp_rows(rows: f64) -> f64 {
    unsafe { externs::clamp_row_est(rows) }
}
