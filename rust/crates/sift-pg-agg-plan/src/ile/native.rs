use crate::guard::call_host;
use crate::pg::NodeOpt;
use crate::plan::host::pg as host_pg;
use crate::plan::join::pg::u64_p;
use core::ffi::c_int;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::{externs, mcxt, pg_try_call, server};
use sift_pg_sys as sys;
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

#[inline]
pub(super) fn append_int_ptr(arg0: NodeOpt<'_>, arg1: impl HostWord) -> Result<Ptr, SiftError> {
    unsafe { pg_try_call(|| server::lappend_int(arg0.as_ptr().cast(), arg1.word() as c_int).cast()) }
}
#[inline]
pub(super) fn attname(arg0: Ptr, arg1: impl HostWord) -> Result<Ptr, SiftError> {
    unsafe {
        let attr = sys::pg_tupdesc_full_attr(arg0.cast(), (arg1.word() as usize) - 1);
        let name = attr.byte_add(sys::pg_layout().att_name).cast::<sys::pg::NameData>();
        Ok((*name).data.as_ptr().cast_mut().cast())
    }
}
#[inline]
pub(super) fn attributes_ptr(arg0: Ptr, arg1: impl HostWord, arg2: Ptr) -> Result<Ptr, SiftError> {
    unsafe {
        pg_try_call(|| {
            let mut attrs: *mut sys::pg::Bitmapset = arg2.cast();
            sys::pg::pull_varattnos(arg0.cast(), arg1.word() as u32, &mut attrs);
            attrs.cast()
        })
    }
}
leaf!(sift_ile_atttype(arg0: u64, arg1: u64), err; atttype_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_bind(arg0: u64, arg1: Ptr, arg2: u64, arg3: u64, arg4: u64, arg5: Ptr, arg6: Ptr), err;
    bind -> u64 = |out| out[0];
    bind_bool -> bool = |out| out[0] != 0
);
#[inline]
pub(super) fn bitmap_bool(arg0: impl HostWord, arg1: impl HostWord, arg2: impl HostWord) -> Result<bool, SiftError> {
    let (a, op, b) = (arg0.word(), arg1.word(), arg2.word());
    Ok(unsafe {
        match op {
            1 => externs::bms_is_member(b as c_int, a as *const _),
            2 => sys::pg_bitmap_words(a as *const _)
                .iter()
                .zip(sys::pg_bitmap_words(b as *const _))
                .any(|(x, y)| (x & y) != 0),
            5 => {
                externs::bms_free(a as *mut _);
                false
            }
            0 | 3 => sys::pg_bitmap_words(a as *const _).iter().any(|&w| w != 0),
            _ => sift_pg_base::pg::ast::bms_iter(a as *const _).find(|&x| x > b as i32).unwrap_or(-1) != 0,
        }
    })
}
leaf!(sift_ile_body(arg0: Ptr), err; body_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(sift_ile_card(arg0: Ptr, arg1: u64); card_raw -> LeafOutput = |out| out);
leaf!(sift_ile_catalog(), err; catalog_raw -> LeafOutput = |out| out);
leaf!(
    sift_ile_catalog_check(arg0: u64, arg1: u64), err;
    catalog_check -> u64 = |out| out[0];
    catalog_check_bool -> bool = |out| out[0] != 0
);
fn change_inner(a0: u64, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    unsafe {
        pg_try_call(|| match a1 {
            0 => {
                server::ChangeVarNodes(a0 as usize as Ptr, a2 as c_int, a3 as c_int, 0);
                0
            }
            1 => u64_p(externs::bms_make_singleton(a0 as c_int)),
            2 => u64_p(server::bms_add_member(a0 as usize as *mut _, a2 as c_int)),
            3 => u64::from(sys::pg::bms_equal(a0 as usize as *const _, a2 as usize as *const _)),
            4 => sys::pg::bms_singleton_member(a0 as usize as *const _) as i64 as u64,
            5 => u64_p(sys::pg::list_concat_copy(a0 as usize as *const _, a2 as usize as *const _)),
            6 => u64::from(server::list_member(a0 as usize as *const _, a2 as usize as *const _)),
            7 => u64_p(sys::pg::list_append_unique_ptr(a0 as usize as *mut _, a2 as usize as *mut _)),
            _ => u64_p(sys::pg::make_restrictinfo(
                a0 as usize as *mut _,
                a2 as usize as *mut _,
                true,
                false,
                false,
                false,
                0,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
            )),
        })
    }
}
macro_rules! wrap_u64 {
    ($inner:ident($($a:ident: $t:ty),*); $n_u:ident, $n_b:ident, $n_p:ident) => {
        #[inline]
        pub(super) fn $n_u($($a: $t),*) -> Result<u64, SiftError> { $inner($($a.word()),*) }
        #[inline]
        pub(super) fn $n_b($($a: $t),*) -> Result<bool, SiftError> { Ok($inner($($a.word()),*)? != 0) }
        #[inline]
        pub(super) fn $n_p($($a: $t),*) -> Result<Ptr, SiftError> { Ok($inner($($a.word()),*)? as usize as Ptr) }
    };
}
wrap_u64!(change_inner(a0: impl HostWord, a1: impl HostWord, a2: impl HostWord, a3: impl HostWord); change, change_bool, change_ptr);
leaf!(sift_ile_children(arg0: u64), err; children_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_close(arg0: u64, arg1: u64, arg2: u64), err;
    close -> u64 = |out| out[0];
    close_ptr -> Ptr = |out| out[0] as Ptr;
    close_raw -> LeafOutput = |out| out
);
#[inline]
pub(super) fn coercion_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        let c = &*arg0.cast::<sys::pg::CoerceViaIO>();
        Ok([u64_p(c.arg), u64::from(c.resulttype), u64::from(c.resultcollid), 0, 0, 0, 0, 0])
    }
}
#[inline]
pub(super) fn const_string_ptr(arg0: NodeOpt<'_>) -> Result<Ptr, SiftError> {
    unsafe {
        if sys::pg_const_isnull(arg0.as_ptr().cast()) {
            return Ok(ptr::null_mut());
        }
        let value = sys::pg_const_value(arg0.as_ptr().cast());
        pg_try_call(|| server::pg_detoast_datum_packed(value as *mut _).cast())
    }
}
#[inline]
pub(super) fn constant_ptr(
    arg0: impl HostWord,
    arg1: impl HostWord,
    arg2: impl HostWord,
    arg3: impl HostWord,
    arg4: impl HostWord,
    arg5: impl HostWord,
    arg6: impl HostWord,
) -> Result<Ptr, SiftError> {
    host_pg::make_const(
        arg0.word(),
        arg1.word() as i64,
        arg2.word(),
        arg3.word() as i64,
        arg4.word(),
        arg5.word(),
        arg6.word(),
    )
}
#[inline]
pub(super) fn constants_raw() -> Result<LeafOutput, SiftError> {
    Ok([(-7i64) as u64, i64::from(sys::pg::INDEX_VAR) as u64, 0, 0, 0, 0, 0, 0])
}
leaf!(
    sift_ile_copy_index(arg0: u64, arg1: u64, arg2: u64, arg3: Ptr, arg4: u64), err;
    copy_index_ptr -> Ptr = |out| out[0] as Ptr;
    copy_index_raw -> LeafOutput = |out| out
);
#[inline]
pub(super) fn cost(arg0: Ptr, arg1: impl HostWord, arg2: impl HostWord, arg3: impl HostWord) -> Result<u64, SiftError> {
    unsafe {
        sys::pg_set_path_rows(arg0.cast(), f64::from_bits(arg1.word()));
        sys::pg_path_set_costs(arg0.cast(), f64::from_bits(arg2.word()), f64::from_bits(arg3.word()));
    }
    Ok(0)
}
leaf!(
    sift_ile_custom_state(arg0: Ptr, arg1: u64, arg2: Ptr), err;
    custom_state -> u64 = |out| out[0];
    custom_state_ptr -> Ptr = |out| out[0] as Ptr;
    custom_state_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_explain(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64), err;
    explain -> u64 = |out| out[0];
    explain_bool -> bool = |out| out[0] != 0;
    explain_ptr -> Ptr = |out| out[0] as Ptr;
    explain_raw -> LeafOutput = |out| out
);
fn expression_inner(a0: u64, op: u64, a2: u64) -> Result<u64, SiftError> {
    let arg0 = a0 as usize as Ptr;
    unsafe {
        if op != 2 && op != 13 {
            return Ok(match op {
                7 => u64::from(externs::bms_is_subset(arg0.cast(), a2 as usize as *const _)),
                8 => u64::from(arg0.is_null() || sys::pg_bitmap_words(arg0.cast()).iter().all(|&w| w == 0)),
                9 => u64::from(externs::list_member_int(arg0.cast(), a2 as c_int)),
                _ => u64_p(sys::pg::get_tle_by_resno(arg0.cast(), a2 as i16)),
            });
        }
        pg_try_call(|| {
            if op == 2 {
                u64_p(externs::eval_const_expressions(ptr::null_mut(), arg0.cast()))
            } else {
                let l = server::lappend(ptr::null_mut(), arg0.cast());
                u64_p(server::lappend(l, a2 as usize as *mut _))
            }
        })
    }
}
wrap_u64!(expression_inner(arg0: Ptr, arg1: impl HostWord, arg2: impl HostWord); expression, expression_bool, expression_ptr);
leaf!(sift_ile_family(arg0: u64), err; family -> u64 = |out| out[0]);
leaf!(sift_ile_family_contains(arg0: u64, arg1: u64), err; family_contains_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_free(arg0: Ptr), err; free -> u64 = |out| out[0]);
leaf!(sift_ile_guc(arg0: u64, arg1: u64), err; guc -> u64 = |out| out[0]; guc_bool -> bool = |out| out[0] != 0);
#[inline]
pub(super) fn hash(arg0: Ptr) -> Result<u64, SiftError> {
    Ok(unsafe {
        let s = sys::pg_str_value(arg0.cast());
        let len = sift_pg_base::cstr::cstr_bytes(s).len() as c_int;
        u64::from(externs::hash_bytes(s.cast(), len))
    })
}
leaf!(sift_ile_having(arg0: Ptr); having_ptr -> Ptr = |out| out[0] as Ptr);
leaf!(
    sift_ile_hooks(arg0: u64, arg1: Ptr, arg2: u64, arg3: Ptr, arg4: Ptr, arg5: Ptr), err;
    hooks -> u64 = |out| out[0]
);
#[inline]
pub(super) fn index_info_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        let ix = &*arg0.cast::<sift_pg_sys::pg::IndexOptInfo>();
        let key0 = if ix.indexkeys.is_null() { 0 } else { i64::from(*ix.indexkeys) as u64 };
        let opfam0 = if ix.opfamily.is_null() { 0 } else { u64::from(*ix.opfamily) };
        let flags = u64::from(ix.hypothetical) | (u64::from(!ix.indpred.is_null()) << 1) | (u64::from(ix.predOK) << 2);
        Ok([u64::from(ix.relam), u64::from(ix.indexoid), u64::from(ix.pages), key0, opfam0, flags, 0, 0])
    }
}
leaf!(sift_ile_indexes(arg0: u64, arg1: u64, arg2: Ptr), err; indexes_bool -> bool = |out| out[0] != 0);
#[inline]
pub(super) fn int_key(arg0: impl HostWord, arg1: impl HostWord) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(arg0.word(), arg1.word()) as u64)
}
#[inline]
pub(super) fn int_list_ptr(arg0: Ptr, arg1: impl HostWord) -> Result<Ptr, SiftError> {
    let n = arg1.word() as usize;
    unsafe {
        pg_try_call(|| {
            let mut l = ptr::null_mut();
            for &v in sift_pg_base::guard::opt_slice(arg0 as *const c_int, n) {
                l = server::lappend_int(l, v);
            }
            l.cast()
        })
    }
}
leaf!(
    sift_ile_json(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    json -> u64 = |out| out[0];
    json_bool -> bool = |out| out[0] != 0;
    json_ptr -> Ptr = |out| out[0] as Ptr;
    json_raw -> LeafOutput = |out| out
);
leaf!(
    sift_ile_make(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: Ptr, arg7: u64, arg8: Ptr), err;
    make -> u64 = |out| out[0];
    make_ptr -> Ptr = |out| out[0] as Ptr;
    make_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_notnull(arg0: u64, arg1: u64), err; notnull_bool -> bool = |out| out[0] != 0);
fn operand_inner(a0: u64, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<u64, SiftError> {
    let arg4 = a4 as usize as Ptr;
    unsafe {
        pg_try_call(|| match a0 {
            0 => {
                sys::pg::IncrementVarSublevelsUp(a1 as usize as *mut _, a2 as c_int, a3 as c_int);
                0
            }
            1 => u64::from(externs::contain_vars_of_level(a1 as usize as *mut _, 1)),
            2 => u64::from(sys::pg::contain_var_clause(a1 as usize as *mut _)),
            3 => u64::from(sys::pg::contain_agg_clause(a1 as usize as *mut _)),
            4 => u64::from(sys::pg::contain_window_function(a1 as usize as *mut _)),
            5 => u64::from(externs::list_member_ptr(a1 as usize as *const _, a2 as usize as *const _)),
            6 => u64_p(server::list_copy_head(a1 as usize as *const _, a2 as c_int)),
            8 => u64_p(sys::pg::list_append_unique(a1 as usize as *mut _, a2 as usize as *mut _)),
            12 => u64_p(sys::pg::bms_copy(a1 as usize as *const _)),
            13 => {
                let be = &*(a1 as usize as *const sys::pg::BoolExpr);
                sys::pg_list_nth_ptr::<sys::pg::Expr>(be.args.cast(), 0).map_or(0, |p| u64_p(p))
            }
            14 => u64::from(
                a1 != 0
                    && sys::pg_node_tag(a1 as usize as *const _) == sys::pg::NodeTag::T_BoolExpr.0 as i32
                    && (*(a1 as usize as *const sys::pg::BoolExpr)).boolop == sys::pg::BoolExprType::NOT_EXPR,
            ),
            15 => u64::from(
                a1 != 0
                    && sys::pg_node_tag(a1 as usize as *const _) == sys::pg::NodeTag::T_BoolExpr.0 as i32
                    && (*(a1 as usize as *const sys::pg::BoolExpr)).boolop == sys::pg::BoolExprType::OR_EXPR,
            ),
            16 => u64_p(sys::pg::makeNullConst(a1 as u32, a2 as i32, a3 as u32)),
            17 => u64_p(sys::pg::makeBoolConst(a1 != 0, a2 != 0)),
            19 => u64_p(sys::pg::makeFromExpr(a1 as usize as *mut _, a2 as usize as *mut _)),
            20 => u64_p(sys::pg::makeVarFromTargetEntry(a1 as c_int, a2 as usize as *mut _)),
            21 => u64_p(sys::pg::make_opclause(a1 as u32, a2 as u32, false, a3 as usize as *mut _, arg4.cast(), 0, 0)),
            22 => u64::from(sys::pg::op_hashjoinable(a1 as u32, a2 as u32)),
            _ => u64::from(sys::pg::match_index_to_operand(a1 as usize as *mut _, a2 as c_int, a3 as usize as *mut _)),
        })
    }
}
wrap_u64!(operand_inner(arg0: impl HostWord, arg1: impl HostWord, arg2: impl HostWord, arg3: impl HostWord, arg4: Ptr); operand, operand_bool, operand_ptr);
pub(crate) fn operators(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> Result<u64, SiftError> {
    Ok(crate::ast_pg::fast::ile_operators(arg0, arg1, arg2, arg3, arg4)?[0])
}
pub(crate) fn operators_raw(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64) -> Result<LeafOutput, SiftError> {
    let r = crate::ast_pg::fast::ile_operators(arg0, arg1, arg2, arg3, arg4)?;
    Ok([r[0], r[1], r[2], r[3], 0, 0, 0, 0])
}
leaf!(
    sift_ile_opfamily_member(arg0: u64, arg1: u64, arg2: u64, arg3: u64), err;
    opfamily_member -> u64 = |out| out[0]
);
leaf!(sift_ile_opname(arg0: u64), err; opname_ptr -> Ptr = |out| out[0] as Ptr);
#[inline]
pub(super) fn parameter_ptr(
    arg0: impl HostWord,
    arg1: impl HostWord,
    arg2: impl HostWord,
    arg3: impl HostWord,
    arg4: impl HostWord,
) -> Result<Ptr, SiftError> {
    let p = host_pg::make_or_copy(8, ptr::null_mut())?;
    unsafe {
        let pm = &mut *p.cast::<sys::pg::Param>();
        pm.paramkind = sys::pg::ParamKind(arg0.word() as u32);
        pm.paramid = arg1.word() as c_int;
        pm.paramtype = arg2.word() as u32;
        pm.paramtypmod = arg3.word() as i32;
        pm.paramcollid = arg4.word() as u32;
        pm.location = -1;
    }
    Ok(p)
}
leaf!(
    sift_ile_partition(arg0: Ptr, arg1: u64);
    partition_ptr -> Ptr = |out| out[0] as Ptr;
    partition_raw -> LeafOutput = |out| out
);
#[inline]
pub(super) fn path_cost_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        let p = &*arg0.cast::<sift_pg_sys::pg::Path>();
        let (s, t) = (p.startup_cost, p.total_cost);
        Ok([
            s.to_bits(),
            t.to_bits(),
            sift_pg_sys::version::strip_disable_cost(s).to_bits(),
            sift_pg_sys::version::strip_disable_cost(t).to_bits(),
            u64::from(sift_pg_sys::version::DISABLED_PATHS_COST_MORE),
            0,
            0,
            0,
        ])
    }
}
#[inline]
pub(super) fn path_info_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        use sys::pg::NodeTag;
        let p = &*arg0.cast::<sys::pg::Path>();
        let t = p.type_;
        let sub: *const sys::pg::Path = match t {
            NodeTag::T_SubqueryScanPath => (*arg0.cast::<sys::pg::SubqueryScanPath>()).subpath,
            NodeTag::T_ProjectionPath => (*arg0.cast::<sys::pg::ProjectionPath>()).subpath,
            NodeTag::T_SortPath => (*arg0.cast::<sys::pg::SortPath>()).subpath,
            NodeTag::T_IncrementalSortPath => (*arg0.cast::<sys::pg::IncrementalSortPath>()).spath.subpath,
            NodeTag::T_GroupPath => (*arg0.cast::<sys::pg::GroupPath>()).subpath,
            NodeTag::T_AggPath => (*arg0.cast::<sys::pg::AggPath>()).subpath,
            NodeTag::T_UniquePath => (*arg0.cast::<sys::pg::UniquePath>()).subpath,
            NodeTag::T_LimitPath => (*arg0.cast::<sys::pg::LimitPath>()).subpath,
            NodeTag::T_MaterialPath => (*arg0.cast::<sys::pg::MaterialPath>()).subpath,
            NodeTag::T_MemoizePath => (*arg0.cast::<sys::pg::MemoizePath>()).subpath,
            NodeTag::T_BitmapHeapPath => (*arg0.cast::<sys::pg::BitmapHeapPath>()).bitmapqual,
            _ => ptr::null(),
        };
        let is_join = matches!(t, NodeTag::T_NestPath | NodeTag::T_HashPath | NodeTag::T_MergePath);
        let idx = (t == NodeTag::T_IndexPath).then(|| &*arg0.cast::<sys::pg::IndexPath>());
        Ok([
            u64::from(p.pathtype == NodeTag::T_FunctionScan) | (u64::from(p.pathtype == NodeTag::T_SeqScan) << 1),
            u64_p(sub),
            idx.map_or(0, |i| u64_p(i.indexinfo)),
            u64_p(p.pathkeys),
            if is_join {
                u64_p((*arg0.cast::<sys::pg::JoinPath>()).outerjoinpath)
            } else if t == NodeTag::T_CustomPath {
                u64_p((*arg0.cast::<sys::pg::CustomPath>()).custom_paths)
            } else {
                0
            },
            if is_join { u64_p((*arg0.cast::<sys::pg::JoinPath>()).innerjoinpath) } else { 0 },
            idx.map_or(0, |i| u64_p(i.indexclauses)),
            idx.map_or(0, |i| i.indexscandir.0 as u64),
        ])
    }
}
#[inline]
pub(super) fn pop(arg0: Ptr) -> Result<u64, SiftError> {
    unsafe { pg_try_call(|| u64_p(sys::pg::list_delete_first(arg0.cast()))) }
}
leaf!(sift_ile_populated(arg0: u64, arg1: u64, arg2: u64), err; populated_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_predicate(arg0: u64, arg1: u64, arg2: u64), err; predicate_bool -> bool = |out| out[0] != 0);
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
#[inline]
pub(super) fn rel_facts_raw(rel: impl HostWord) -> Result<LeafOutput, SiftError> {
    unsafe {
        let r = &*(rel.word() as usize as *const sift_pg_sys::pg::RelOptInfo);
        Ok([
            r.max_attr as u64,
            u64_p(r.notnullattnums),
            u64_p(r.pathlist),
            u64_p(r.subroot),
            u64_p(r.cheapest_total_path),
            u64_p(r.lateral_relids),
            r.baserestrictcost.per_tuple.to_bits(),
            u64_p(r.relids),
        ])
    }
}
#[inline]
pub(super) fn index_facts_raw(index: impl HostWord) -> Result<LeafOutput, SiftError> {
    unsafe {
        let ix = &*(index.word() as usize as *const sift_pg_sys::pg::IndexOptInfo);
        let flags = u64::from(ix.unique)
            | (u64::from(ix.immediate) << 1)
            | (u64::from(ix.hypothetical) << 2)
            | (u64::from(sift_pg_sys::version::index_nulls_not_distinct(ix)) << 3);
        Ok([
            flags,
            ix.nkeycolumns as u64,
            u64_p(ix.indpred),
            u64_p(ix.indexprs),
            u64_p(ix.opfamily),
            u64_p(ix.indexcollations),
            u64_p(ix.rel),
            u64_p(ix.indexkeys),
        ])
    }
}
#[inline]
pub(super) fn path_facts_raw(path: impl HostWord) -> Result<LeafOutput, SiftError> {
    unsafe {
        let p = &*(path.word() as usize as *const sift_pg_sys::pg::Path);
        let gather =
            p.type_ == sift_pg_sys::pg::NodeTag::T_GatherPath || p.type_ == sift_pg_sys::pg::NodeTag::T_GatherMergePath;
        let flags = u64::from(!p.param_info.is_null())
            | (u64::from(gather) << 1)
            | (u64::from(sift_pg_sys::version::path_disabled(p)) << 2);
        let req_outer = if p.param_info.is_null() { ptr::null_mut() } else { (*p.param_info).ppi_req_outer };
        Ok([
            flags,
            p.startup_cost.to_bits(),
            sift_pg_sys::version::strip_disable_cost(p.total_cost).to_bits(),
            sift_pg_sys::pg::disable_cost.to_bits(),
            p.total_cost.to_bits(),
            p.rows.to_bits(),
            u64_p(req_outer),
            u64_p(p.parent),
        ])
    }
}
#[inline]
pub(super) fn rel_paths_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        let r = &*arg0.cast::<sift_pg_sys::pg::RelOptInfo>();
        let exprs = if r.reltarget.is_null() { 0 } else { u64_p((*r.reltarget).exprs) };
        Ok([u64_p(r.indexlist), exprs, u64_p(r.reltarget), 0, 0, 0, 0, 0])
    }
}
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
#[inline]
pub(super) fn restriction_raw(arg0: Ptr) -> Result<LeafOutput, SiftError> {
    unsafe {
        let ri = arg0.cast();
        let flags = u64::from(sys::pg_rinfo_pseudoconstant(ri))
            | (u64::from(sys::pg_rinfo_can_join(ri)) << 1)
            | (u64::from(sys::pg_rinfo_is_pushed_down(ri)) << 2)
            | (u64::from(sys::pg_rinfo_is_clone(ri)) << 3);
        Ok([
            u64_p(sys::pg_rinfo_clause(ri)),
            u64_p(sys::pg_rinfo_clause_relids(ri)),
            u64_p(sys::pg_rinfo_left_relids(ri)),
            u64_p(sys::pg_rinfo_right_relids(ri)),
            u64_p(sys::pg_rinfo_outer_relids(ri)),
            u64_p(sys::pg_rinfo_mergeopfamilies(ri)),
            flags,
            0,
        ])
    }
}
leaf!(sift_ile_rls(arg0: u64, arg1: u64), err; rls -> u64 = |out| out[0]);
#[inline]
pub(super) fn rte_ptr(arg0: Ptr, arg1: impl HostWord) -> Result<Ptr, SiftError> {
    let idx = arg1.word() as usize;
    if arg0.is_null() || idx == 0 {
        return Ok(core::ptr::null_mut());
    }
    // SAFETY: `arg0` is a live `PlannerInfo`; bounds-checked against `simple_rel_array_size`.
    unsafe {
        let p = arg0.cast();
        let rtes = sift_pg_sys::pg_planner_rtes(p);
        if !rtes.is_null() {
            let sz = sift_pg_sys::pg_planner_rel_count(p).max(0) as usize;
            return Ok(sift_pg_base::guard::opt_slice(rtes, sz).get(idx).map_or(core::ptr::null_mut(), |&r| r.cast()));
        }
        let parse = sift_pg_sys::pg_planner_parse(p);
        let rtable = sift_pg_sys::pg_query_rtable(parse);
        Ok(sift_pg_sys::pg_list_nth_ptr::<sift_abi::PgNode>(rtable, idx - 1).unwrap_or(core::ptr::null_mut()))
    }
}
#[inline]
pub(super) fn rte(arg0: Ptr, arg1: impl HostWord) -> Result<u64, SiftError> {
    Ok(u64_p(rte_ptr(arg0, arg1)?))
}
#[inline]
pub(super) fn set_int(arg0: Ptr, arg1: impl HostWord, arg2: impl HostWord) -> Result<u64, SiftError> {
    unsafe {
        let l = &*arg0.cast::<sys::pg::List>();
        (*l.elements.add(arg1.word() as usize)).int_value = arg2.word() as c_int;
    }
    Ok(0)
}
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
leaf!(
    sift_ile_store(arg0: u64), err;
    store_bool -> bool = |out| out[0] != 0
);
leaf!(
    sift_ile_store_stats(arg0: u64, arg1: u64, arg2: u64, arg3: u64, arg4: u64, arg5: u64, arg6: u64), err;
    store_stats -> u64 = |out| out[0];
    store_stats_bool -> bool = |out| out[0] != 0;
    store_stats_f64 -> f64 = |out| f64::from_bits(out[0]);
    store_stats_ptr -> Ptr = |out| out[0] as Ptr
);
leaf!(sift_ile_subtransaction(arg0: Ptr, arg1: Ptr), err; subtransaction_bool -> bool = |out| out[0] != 0);
leaf!(sift_ile_superset(arg0: u64, arg1: Ptr, arg2: Ptr), err; superset -> u64 = |out| out[0]);
leaf!(sift_ile_type_cache(arg0: u64), err; type_cache_raw -> LeafOutput = |out| out);
pub(crate) fn type_info(arg0: u64, arg1: u64) -> Result<u64, SiftError> {
    crate::ast_pg::fast::ile_type_info(arg0, arg1)
}
pub(crate) fn type_info_bool(arg0: u64, arg1: u64) -> Result<bool, SiftError> {
    Ok(crate::ast_pg::fast::ile_type_info(arg0, arg1)? != 0)
}
leaf!(
    sift_ile_unpack(arg0: u64, arg1: Ptr, arg2: Ptr, arg3: u64), err;
    unpack -> u64 = |out| out[0];
    unpack_ptr -> Ptr = |out| out[0] as Ptr
);
#[inline]
pub(super) fn var_ptr(
    arg0: impl HostWord,
    arg1: impl HostWord,
    arg2: impl HostWord,
    arg3: impl HostWord,
    arg4: impl HostWord,
    arg5: impl HostWord,
) -> Result<Ptr, SiftError> {
    host_pg::make_var(arg0.word(), arg1.word() as i64, arg2.word(), arg3.word() as i64, arg4.word(), arg5.word())
}
leaf!(
    sift_ile_visibility(arg0: u64, arg1: u64, arg2: Ptr, arg3: Ptr, arg4: Ptr, arg5: Ptr, arg6: Ptr, arg7: u64, arg8: u64, arg9: Ptr), err;
    visibility -> u64 = |out| out[0];
    visibility_bool -> bool = |out| out[0] != 0;
    visibility_raw -> LeafOutput = |out| out
);
leaf!(sift_ile_width(arg0: u64, arg1: u64), err; width -> u64 = |out| out[0]);

pub(super) fn examine_rtes() -> Result<u64, SiftError> {
    Ok(crate::plan::consts::QTW_EXAMINE_RTES_BEFORE_WORD)
}
pub(super) fn skip_join_aliases() -> Result<u64, SiftError> {
    Ok(crate::plan::consts::QTW_IGNORE_JOINALIASES)
}
pub(super) fn clauses_ptr(arg0: Ptr) -> Result<Ptr, SiftError> {
    host_pg::ast_actual_clauses(arg0, 0)
}
pub(super) fn cons_ptr(arg0: Ptr, arg1: Ptr) -> Result<Ptr, SiftError> {
    Ok(PgRefOpt::as_ptr(crate::plan::bridge::pg::lcons(
        unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(arg0) },
        u64_p(arg1),
    )?))
}
pub(super) fn string_ptr(arg0: &core::ffi::CStr) -> Result<Ptr, SiftError> {
    host_pg::make_string(arg0.as_ptr().cast_mut().cast(), 1)
}
pub(super) fn varnos_ptr(arg0: NodeOpt<'_>, arg1: NodeOpt<'_>) -> Result<Ptr, SiftError> {
    host_pg::ast_varnos(arg1.as_ptr(), arg0.as_ptr())
}
pub(super) fn vars_ptr(arg0: Ptr) -> Result<Ptr, SiftError> {
    host_pg::ast_var_clause(arg0, i64::from(sys::pg_layout().pvc_recurse_placeholders))
}
pub(super) fn concat_ptr(arg0: Ptr, arg1: Ptr) -> Result<Ptr, SiftError> {
    unsafe { pg_try_call(|| server::list_concat(arg0.cast(), arg1.cast()).cast()) }
}
pub(super) fn const_value(arg0: Ptr) -> Result<u64, SiftError> {
    Ok(unsafe { sys::pg_const_value(arg0.cast()) as u64 })
}
pub(super) fn copy_list_ptr(arg0: NodeOpt<'_>) -> Result<Ptr, SiftError> {
    unsafe { pg_try_call(|| server::list_copy(arg0.as_ptr().cast()).cast()) }
}
pub(super) fn current() -> Result<Ptr, SiftError> {
    Ok(mcxt::mcxt_current().cast())
}

pub(super) fn string_value_ptr(arg0: Ptr) -> Result<Ptr, SiftError> {
    Ok(unsafe { sys::pg_str_value(arg0.cast()).cast() })
}
pub(super) fn var_ref<'a>(
    a0: impl HostWord,
    a1: impl HostWord,
    a2: impl HostWord,
    a3: impl HostWord,
    a4: impl HostWord,
    a5: impl HostWord,
) -> Result<sift_pg_base::pg::borrow::PgRef<'a, sys::pg::Var>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(var_ptr(a0, a1, a2, a3, a4, a5)?) }
}
pub(super) fn state_target<'a>(
    a0: Ptr,
    a1: impl HostWord,
    a2: impl HostWord,
    name: &core::ffi::CStr,
    a4: impl HostWord,
) -> Result<sift_pg_base::pg::borrow::PgRef<'a, sys::pg::TargetEntry>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(state_ptr(a0, a1, a2, name.as_ptr().cast_mut().cast(), a4)?) }
}
pub(super) fn string_expr<'a>(s: &core::ffi::CStr) -> Result<super::key_rels::Expr<'a>, SiftError> {
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(string_ptr(s)?.cast()) })
}
pub(super) fn having_expr<'a>(a0: Ptr) -> Result<super::key_rels::Expr<'a>, SiftError> {
    Ok(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(having_ptr(a0)?.cast()) })
}
pub(super) fn clamp_rows(rows: f64) -> f64 {
    sift_pg_sys::pg::clamp_row_est(rows)
}
