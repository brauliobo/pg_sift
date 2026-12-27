//! Catalog / stats / planner `pg_try` arms (`op >= 59`) for `agg::plan::host::rewrite`.
#![cfg(feature = "host-pg")]
use super::u2p;
use crate::plan::host::inspect;
use crate::plan::host::pg_leaf;
use sift_host::SiftError;
use std::ffi::CString;

pub fn pg_try_cat(op: u32, args: &[u64]) -> Result<[u64; 4], SiftError> {
    let g = |i: usize| args.get(i).copied().unwrap_or(0);
    let mut out = [0u64; 4];
    match op {
        59 => {
            let a = pg_leaf::sort_operators(g(0), g(1), g(2))?;
            out[0..3].copy_from_slice(&[a.sort,a.eq,a.hashable]);
        }
        68 => {
            let a=pg_leaf::expression_info(u2p(g(0)))?;
            out[0] = a.ty;
            out[1] = a.typmod as u64;
            out[2] = a.collation;
        }
        69 => {
            if g(0) != 0 {
                let a = pg_leaf::function_info(g(0))?;
                out[0] = a.name as u64;
                out[1] = a.namespace;
                out[2] = a.result_type;
            }
        }
        70 | 71 => {
            if g(0) != 0 {
                let a = pg_leaf::operator_info(g(0))?;
                if op == 70 {
                    out=[a.function,a.strict,a.commutator,a.negator];
                } else {
                    out[..2].copy_from_slice(&[a.name as u64, a.restriction]);
                }
            }
            if op == 71 {
                out[2] = pg_leaf::function_info(g(1))?.strict;
                out[3] = if g(2)==0{0}else{pg_leaf::opclass_family(g(2) as u32)?};
            }
        }
        72 => {
            if g(0) != 0 && g(1) != 0 {
                out[0] = pg_leaf::operator_strategy(g(0), g(1))?;
                out[1] = pg_leaf::in_family(g(0), g(1))?;
            }
            if g(0) != 0 && g(2) != 0 {
                let a = pg_leaf::join_support(g(0), g(2))?;
                out[2] = (a.flags >> 1) & 1;
                out[3] = a.flags & 1;
            }
        }
        73 => {
            out[0] = match g(4) {
                0 => {
                    pg_leaf::family_member(g(0), g(1), g(2), g(3) as i64)?
                }
                1 => {
                    pg_leaf::compatible_equality(g(0), g(1))?
                }
                2 => {
                    pg_leaf::binary_coercible(g(0) as u32, g(1) as u32)?
                }
                _ => {
                    pg_leaf::lookup_operator(g(2), g(3), u64::from(g(0) != 0), u2p(g(1)))?
                }
            };

        }
        75 => {
            let a = pg_leaf::equality_operator(g(0))?;
            out[0] = a.eq;
            out[1] = a.reverse;
        }
        77 => out[0] = pg_leaf::lookup_function(g(1), u2p(g(0)))?,
        78 => match g(4) {
            0 => {
                if g(0) != 0 {
                    let oid=g(0) as u32;out=[pg_leaf::type_base(oid)?,pg_leaf::type_element(oid)?,pg_leaf::type_array(oid)?,pg_leaf::type_row(oid)?];
                }
            }
            1 => {
                if g(0) != 0 && g(1) != 0 {
                    out[0] = pg_leaf::attribute_type(g(0), g(1) as i64)?;
                }
                out[1] = if g(2)==0{0}else{pg_leaf::type_collatable(g(2) as u32)?};
                out[2] = if g(3)==0{0}else{pg_leaf::deterministic(g(3) as u32)?};
                out[3] = if g(0)==0{0}else{pg_leaf::has_subclass(g(0))?};
            }
            3 => {
                out[0] = if g(0)==0{0}else{pg_leaf::type_array(g(0) as u32)?};
            }
            _ => {
                if g(0) != 0 {
                    out[0] = pg_leaf::relation_name(g(0))? as u64;
                        out[1] = pg_leaf::relation_kind(g(0))?;
                }
            }
        },
        80 => {
            let a = pg_leaf::attribute_layout(g(0), g(1) as i64)?;
            out[0] = a.ty;
            out[1] = a.typmod as u64;
            out[2] = a.collation;
        }
        81 => {
            let a = pg_leaf::type_layout(g(0) as u32)?;
            out[0] = a.len as u64;
            out[1] = a.byval;
            out[2] = a.align;
            out[3] = a.width as u64;
        }
        83 => {
            let a = pg_leaf::type_cache(g(0), g(1) as i64)?;
            if g(2) == 1 {
                out[0..4].copy_from_slice(&[a.eq,a.lt,a.gt,a.btree_family]);
            } else {
                out[0] = a.hash_proc;
                out[1] = a.cache as u64;
                out[2] = a.collation;
            }
        }
        84 => {
            if g(0)==0 {
 let a=pg_leaf::lookup_aggregate(g(1),core::ptr::null_mut())?;
 if a.found!=0 {out[0]=1;out[1]=a.transition;}
} else {
 let a=pg_leaf::lookup_procedure(g(1))?;
 if a.found!=0 {out[0]=1;out[1]=(a.flags>>1)&1;out[2]=(a.flags>>4)&1;out[3]=a.namespace;}
}
        }
        85 => {
            let a = pg_leaf::constraint_info(i64::from(g(0) != 0), g(1), g(2) as i64, g(3), g(4) as i64, g(5), g(6), g(7))?;
            out[0..3].copy_from_slice(&[a.ok,a.family,a.collation]);
        }
        86 => match g(0) {
            0 => out[0] = pg_leaf::call_unary(g(1), g(2), g(3))?,
            1 => out[0] = pg_leaf::call_binary_bool(g(1), g(2), g(3), g(4))?,
            _ => out[0] = pg_leaf::compare_range(u2p(g(1)), g(2), g(3))? as u64,
        },
        87 => match g(0) {
            0 => out[0] = pg_leaf::datum_equal(g(1), g(2), i64::from(g(3) != 0), g(4) as i64)?,
            1 => out[0] = pg_leaf::image_hash(g(1), i64::from(g(2) != 0), g(3) as i64)?,
            2 => out[0] = pg_leaf::image_equal(g(1), g(2), i64::from(g(3) != 0), g(4) as i64)?,
            3 => out[0] = pg_leaf::range_empty(g(1))?,
            _ => out[0] = pg_leaf::text_with_len(u2p(g(1)), g(2) as i64)? as u64,
        },
        88 => out[0] = pg_leaf::construct_array(u2p(g(0)), u2p(if g(6) != 0 { g(1) } else { 0 }), g(3), g(5), g(2) as i64, g(4) as i64)? as u64,
        89 => out[0] = pg_leaf::make_range(u2p(g(0)), g(1), g(2), g(3))?,
        91 => {
            let a = pg_leaf::packed_bytes(g(0))?;
            out[0] = a.data as u64;
            out[1] = a.len;
        }
        93 => out[0] = pg_leaf::datum_hash(g(0), i64::from(g(1) != 0), g(2) as i64)?,
        94 => match g(0) {
            0 => out[0] = pg_leaf::index_open(g(1), 1)? as u64,
            1 => {
                pg_leaf::index_close(u2p(g(1)), 0)?;
            }
            2 => {
                pg_leaf::explain_text(u2p(g(3)), u2p(g(1)), u2p(g(2)))?;
            }
            3 => {
                pg_leaf::explain_integer(u2p(g(3)), u2p(g(1)), g(2) as i64)?;
            }
            _ => {
                pg_leaf::explain_list(u2p(g(3)), u2p(g(1)), u2p(g(2)))?;
            }
        },
        96 => {
            pg_leaf::ast_check_stack()?;
        }
        97=>{let (root,rel,path,arg)=(u2p(g(0)),u2p(g(1)),u2p(g(2)),u2p(g(3)));out[0]=match g(6){
0=>pg_leaf::sort_path(root,rel,path,arg,f64::from_bits(g(4)))?,
1=>pg_leaf::incremental_sort(root,rel,path,arg,g(4) as i64,f64::from_bits(g(5)))?,
2=>pg_leaf::project_path(root,rel,path,arg)?,
_=>pg_leaf::subquery_path(root,rel,path,u64::from(g(3)!=0),u2p(g(4)),u2p(g(5)))?,
} as u64;}
99=>out[0]=pg_leaf::aggregate_path(u2p(g(0)),u2p(g(1)),u2p(g(2)),u2p(g(3)),g(4),u2p(g(5)),u2p(g(6)),f64::from_bits(g(7)))? as u64,
100=>out[0]=pg_leaf::grouping_path(u2p(g(0)),u2p(g(1)),u2p(g(2)),u2p(g(3)),g(4),u2p(g(5)))? as u64,
        103 => match g(3) {
            0 => {
                pg_leaf::add_path(u2p(g(0)), u2p(g(1)))?;
            }
            1 => {
                pg_leaf::cheapest(u2p(g(0)))?;
            }
            2 => out[0] = pg_leaf::compare_total(u2p(g(0)), u2p(g(1)))? as u64,
            3 => out[0] = pg_leaf::clamp_rows(f64::from_bits(g(0)))?.to_bits(),
            4 => out[0] = pg_leaf::pathkeys_contained(u2p(g(0)), u2p(g(1)))?,
            5 => out[0] = pg_leaf::sort_pathkeys(u2p(g(0)), u2p(g(1)), u2p(g(2)))? as u64,
            6 => out[0] = pg_leaf::copy_target(u2p(g(0)))? as u64,
            7 => {
                pg_leaf::cost_target(u2p(g(0)), u2p(g(1)))?;
            }
            8 => out[0] = pg_leaf::estimate_groups(u2p(g(0)), u2p(g(1)), f64::from_bits(g(2)))?.to_bits(),
            _ => out[0] = pg_leaf::hash_limit()?,
        },
        108 => {
            let a = pg_leaf::pathkeys_prefix(u2p(g(0)), u2p(g(1)))?;
            out[0] = a.contained;
            out[1] = a.prefix as u64;
        }
        112 => {
            let a = pg_leaf::qual_cost(u2p(g(0)), u2p(g(1)), 0)?;
            out[0] = a.startup.to_bits();
            out[1] = a.per_tuple.to_bits();
        }
        114 => out[0] = pg_leaf::page_costs(g(0))?.random.to_bits(),
        116 => match g(4) {
            0 => out[0] = pg_leaf::base_rel(u2p(g(0)), g(1) as i64)? as u64,
            1 => out[0] = pg_leaf::join_rel(u2p(g(0)), u2p(g(1)))? as u64,
            2 => out[0] = pg_leaf::upper_rel(u2p(g(0)), g(1), core::ptr::null_mut())? as u64,
            3 => out[0] = pg_leaf::placeholder_eval(u2p(g(0)), u2p(g(1)))? as u64,
            4 => {
                out[0] = pg_leaf::ast_add_nulling(u2p(g(0)),u2p(g(1)),u2p(g(2)))?
                    as u64
            }
            5 => out[0] = pg_leaf::ast_adjust_appendrel(u2p(g(1)),u2p(g(0)),u2p(g(2)),u2p(g(3)))? as u64,
            6 => {
                out[0] =
                    pg_leaf::ast_implied(u2p(g(0)),u2p(g(1)),0)?
            }
            7 => {
                out[0] =
                    pg_leaf::ast_actual_clauses(u2p(g(0)),0)? as u64
            }
            _ => out[0] = pg_leaf::planner_rte(u2p(g(1)), g(0))? as u64,
        },
        124 => out[0] = pg_leaf::equivalent_members(u2p(g(0)), g(1) as i64)? as u64,
        125 => {
            let a = pg_leaf::sort_cost(u2p(g(0)), f64::from_bits(g(1)), f64::from_bits(g(2)), g(3) as i64, f64::from_bits(g(4)), g(5) as i64, f64::from_bits(g(6)))?;
            out[0] = a.startup.to_bits();
            out[1] = a.total.to_bits();
        }
        126 => match g(3) {
            0 => out[0] = pg_leaf::group_hashable(u2p(g(0)))?,
            1 => {
                out[0] = inspect::disabled(u2p(g(0)));
            }
            2 => {
                pg_leaf::adjust_disabled(u2p(g(0)), u2p(g(1)), u2p(g(2)))?;
            }
            3 => out[0] = pg_leaf::disabled_sort_cost()?.to_bits(),
            4 => out[0] = pg_leaf::sort_operator(u2p(g(0)), g(1))?,
            5 => out[0] = pg_leaf::nulls_equal(u2p(g(0)))?,
            6 => out[0] = pg_leaf::outer_nulling(u2p(g(0)), u2p(g(1)))? as u64,
            7 => out[0] = pg_leaf::copy_custom(u2p(g(0)))? as u64,
            8 => out[0] = pg_leaf::format_int(u2p(g(0)),g(1) as i32)? as u64,
            9 => {
                let a = pg_leaf::hash_limit()?;
                let lim_kb = a / 1024;
                let msg = format!(
                    "{:.0} groups need {:.0} kB, a hash aggregate gets {lim_kb} kB",
                    f64::from_bits(g(0)),
                    f64::from_bits(g(1))
                );
                if let Ok(cs) = CString::new(msg) {
                    out[0] = pg_leaf::duplicate(cs.as_ptr().cast_mut().cast())? as u64;
                }
            }
            10 => out[0] = pg_leaf::format_string(c"%s() OVER is not an aggregate: only aggregates over the whole set are computed with the top-N".as_ptr().cast_mut().cast(),u2p(g(1)))? as u64,
            _ => {
                let msg = if g(0) != 0 {
                    u2p(g(0))
                } else {
                    c"%s OVER () is not an aggregate the scan computes over its arguments and filter".as_ptr().cast_mut().cast()
                };
                out[0] = pg_leaf::format_string(msg,u2p(g(1)))? as u64;
            }
        },
        _ => {}
    }
    Ok(out)
}
