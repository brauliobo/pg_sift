//! ILE planner node constructors and accessors ported from `postgres/ast/node.c`.
use crate::ast_pg::pg_try_status;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_sys::pg;

const F_ROW_NUMBER: pg::Oid = 3100;
const INT8OID: pg::Oid = 20;
const FRAMEOPTION_DEFAULTS: i32 = 0x00001 | 0x00004 | 0x00010 | 0x00200; // NONDEFAULT=0, RANGE|START_UNBOUNDED_PRECEDING|END_CURRENT_ROW

#[inline]
fn u_ptr<T>(p: *const T) -> u64 {
    p as usize as u64
}

#[inline]
unsafe fn p2(out: *mut u64, a: u64, b: u64) -> u64 {
    unsafe {
        *out = a;
        *out.add(1) = b;
    }
    a
}

#[inline]
unsafe fn p3(out: *mut u64, a: u64, b: u64, c: u64) -> u64 {
    unsafe {
        *out = a;
        *out.add(1) = b;
        *out.add(2) = c;
    }
    a
}

#[inline]
unsafe fn p4(out: *mut u64, a: u64, b: u64, c: u64, d: u64) -> u64 {
    unsafe {
        *out = a;
        *out.add(1) = b;
        *out.add(2) = c;
        *out.add(3) = d;
    }
    a
}

#[inline]
unsafe fn p6(out: *mut u64, a: u64, b: u64, c: u64, d: u64, e: u64, f: u64) -> u64 {
    unsafe {
        *out = a;
        *out.add(1) = b;
        *out.add(2) = c;
        *out.add(3) = d;
        *out.add(4) = e;
        *out.add(5) = f;
    }
    a
}

#[inline]
unsafe fn alloc_copy<T>(src: *const T) -> *mut T {
    unsafe {
        let dst = pg::MemoryContextAlloc(pg::CurrentMemoryContext, size_of::<T>()).cast::<T>();
        ptr::copy_nonoverlapping(src, dst, 1);
        dst
    }
}

#[inline]
unsafe fn alloc_node<T>(tag: pg::NodeTag) -> *mut T {
    unsafe {
        let dst = pg::MemoryContextAllocZero(pg::CurrentMemoryContext, size_of::<T>()).cast::<T>();
        (*dst.cast::<pg::Node>()).type_ = tag;
        dst
    }
}

#[inline]
unsafe fn list_make1(ptr_val: *mut c_void) -> *mut pg::List {
    unsafe { pg::list_make1_impl(pg::NodeTag::T_List, pg::ListCell { ptr_value: ptr_val }) }
}

#[inline]
unsafe fn bms_is_empty(a: *const pg::Bitmapset) -> bool {
    a.is_null()
}

#[inline]
fn list_len(list: *const pg::List) -> i32 {
    if list.is_null() { 0 } else { unsafe { (*list).length } }
}

unsafe fn ile_make_expression(
    arg1: u64,
    arg2: u64,
    arg3: u64,
    arg4: u64,
    arg5: u64,
    arg6: u64,
    arg7: u64,
    arg8: u64,
    out: *mut u64,
) -> u64 {
    unsafe {
        match arg1 {
            0 => {
                let cw = alloc_node::<pg::CaseWhen>(pg::NodeTag::T_CaseWhen);
                (*cw).expr = arg2 as usize as *mut pg::Expr;
                (*cw).result = arg3 as usize as *mut pg::Expr;
                (*cw).location = -1;
                let ce = alloc_node::<pg::CaseExpr>(pg::NodeTag::T_CaseExpr);
                (*ce).casetype = arg4 as pg::Oid;
                (*ce).casecollid = arg5 as pg::Oid;
                (*ce).args = list_make1(cw.cast());
                (*ce).defresult = arg6 as usize as *mut pg::Expr;
                (*ce).location = -1;
                u_ptr(ce)
            }
            1 => {
                let nt = alloc_node::<pg::NullTest>(pg::NodeTag::T_NullTest);
                (*nt).arg = arg2 as usize as *mut pg::Expr;
                (*nt).nulltesttype = pg::NullTestType::IS_NULL;
                (*nt).argisrow = false;
                u_ptr(nt)
            }
            2 => {
                let rte = alloc_node::<pg::RangeTblEntry>(pg::NodeTag::T_RangeTblEntry);
                (*rte).rtekind = pg::RTEKind::RTE_SUBQUERY;
                (*rte).subquery = arg2 as usize as *mut pg::Query;
                (*rte).lateral = arg3 != 0;
                (*rte).eref = pg::makeAlias(arg4 as usize as *const c_char, arg5 as usize as *mut pg::List);
                (*rte).inFromCl = true;
                u_ptr(rte)
            }
            3 => {
                let wc = alloc_node::<pg::WindowClause>(pg::NodeTag::T_WindowClause);
                (*wc).partitionClause = arg2 as usize as *mut pg::List;
                (*wc).orderClause = arg3 as usize as *mut pg::List;
                (*wc).frameOptions = FRAMEOPTION_DEFAULTS;
                (*wc).winref = 1;
                let wf = alloc_node::<pg::WindowFunc>(pg::NodeTag::T_WindowFunc);
                (*wf).winfnoid = F_ROW_NUMBER;
                (*wf).wintype = INT8OID;
                (*wf).winref = 1;
                (*wf).location = -1;
                p2(out, u_ptr(wc), u_ptr(wf))
            }
            4 => {
                let root = arg2 as usize as *mut pg::PlannerInfo;
                let rte = arg3 as usize as *mut pg::RangeTblEntry;
                pg::expand_planner_arrays(root, 1);
                (*(*root).parse).rtable = pg::lappend((*(*root).parse).rtable, rte.cast());
                let idx = list_len((*(*root).parse).rtable) as usize;
                *(*root).simple_rte_array.add(idx) = rte;
                idx as u64
            }
            5 => {
                let og = arg2 as usize as *const pg::RangeTblEntry;
                let cp = alloc_copy(og);
                (*cp).eref = pg::copyObjectImpl((*og).eref.cast()).cast();
                if arg3 != 0 {
                    let eref = (*cp).eref;
                    ptr::write_bytes(cp, 0, 1);
                    (*cp).type_ = pg::NodeTag::T_RangeTblEntry;
                    (*cp).rtekind = (*og).rtekind;
                    (*cp).eref = eref;
                    (*cp).lateral = true;
                    (*cp).functions = arg4 as usize as *mut pg::List;
                    (*cp).funcordinality = (*og).funcordinality;
                    (*cp).inFromCl = (*og).inFromCl;
                    (*cp).coltypes = (*og).coltypes;
                    (*cp).coltypmods = (*og).coltypmods;
                    (*cp).colcollations = (*og).colcollations;
                } else if arg4 != 0 {
                    let alias = pg::makeAlias((*(*og).eref).aliasname, ptr::null_mut());
                    ptr::write_bytes(cp, 0, 1);
                    (*cp).type_ = pg::NodeTag::T_RangeTblEntry;
                    (*cp).rtekind = pg::RTEKind::RTE_RESULT;
                    (*cp).eref = alias;
                    (*cp).inFromCl = true;
                }
                u_ptr(cp)
            }
            6 => {
                let dim = if arg2 != 0 {
                    alloc_copy(arg2 as usize as *const pg::RelOptInfo)
                } else {
                    alloc_node::<pg::RelOptInfo>(pg::NodeTag::T_RelOptInfo)
                };
                (*dim).reloptkind = pg::RelOptKind::RELOPT_BASEREL;
                (*dim).relid = arg3 as pg::Index;
                (*dim).relids = pg::bms_make_singleton(arg3 as i32);
                (*dim).rtekind = pg::RTEKind(arg4 as u32);
                (*dim).reltarget = arg5 as usize as *mut pg::PathTarget;
                (*dim).subroot = arg6 as usize as *mut pg::PlannerInfo;
                (*dim).lateral_relids = arg7 as usize as *mut pg::Bitmapset;
                (*dim).lateral_vars = ptr::null_mut();
                (*dim).subplan_params = ptr::null_mut();
                (*dim).baserestrictinfo = ptr::null_mut();
                (*dim).joininfo = ptr::null_mut();
                (*dim).pathlist = ptr::null_mut();
                (*dim).partial_pathlist = ptr::null_mut();
                if arg8 != 0 {
                    let src = arg8 as usize as *const pg::RelOptInfo;
                    (*dim).rows = (*src).rows;
                    (*dim).tuples = (*src).tuples;
                    (*dim).cheapest_total_path = (*src).cheapest_total_path;
                }
                u_ptr(dim)
            }
            7 => {
                let dim = arg2 as usize as *mut pg::RelOptInfo;
                let sub = arg3 as usize as *mut pg::Path;
                let sp = alloc_node::<pg::SubqueryScanPath>(pg::NodeTag::T_SubqueryScanPath);
                (*sp).path.pathtype = pg::NodeTag::T_SubqueryScan;
                (*sp).path.parent = dim;
                (*sp).path.pathtarget = (*dim).reltarget;
                (*sp).path.parallel_safe = (*sub).parallel_safe;
                (*sp).path.rows = (*sub).rows;
                (*sp).path.startup_cost = (*sub).startup_cost;
                (*sp).path.total_cost = f64::from_bits(arg4);
                (*sp).subpath = sub;
                (*dim).rows = (*sub).rows;
                let list = list_make1(sp.cast());
                (*dim).pathlist = list;
                (*dim).cheapest_parameterized_paths = list;
                (*dim).cheapest_startup_path = sp.cast();
                (*dim).cheapest_total_path = sp.cast();
                u_ptr(sp)
            }
            8 => {
                let c = alloc_copy(arg2 as usize as *const pg::RestrictInfo);
                (*c).clause = arg3 as usize as *mut pg::Expr;
                u_ptr(c)
            }
            9 => {
                let rel = arg2 as usize as *mut pg::RelOptInfo;
                (*rel).baserestrictinfo = pg::lappend((*rel).baserestrictinfo, arg3 as usize as *mut c_void);
                0
            }
            _ => {
                let ri = arg2 as usize as *mut pg::RestrictInfo;
                (*ri).is_pushed_down = arg3 != 0;
                (*ri).pseudoconstant = arg4 != 0;
                0
            }
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_partition(arg0: *mut c_void, arg1: u64, out: *mut u64) -> SiftStatus {
    unsafe {
        *out = match arg1 {
            0 => u_ptr((*arg0.cast::<pg::PartitionPruneInfo>()).prune_infos),
            1 => {
                let p = &*arg0.cast::<pg::PartitionedRelPruneInfo>();
                p2(out, u_ptr(p.initial_pruning_steps), u_ptr(p.exec_pruning_steps))
            }
            _ => u_ptr((*arg0.cast::<pg::PartitionPruneStepOp>()).exprs),
        };
    }
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_copy_index(
    arg0: u64,
    arg2: u64,
    arg3: u64,
    arg4: *mut c_void,
    arg5: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        if arg2 == 3 {
            let orig = arg0 as usize as *const pg::RelOptInfo;
            let rel = alloc_copy(orig);
            (*rel).pathlist = ptr::null_mut();
            (*rel).ppilist = ptr::null_mut();
            (*rel).partial_pathlist = ptr::null_mut();
            (*rel).cheapest_parameterized_paths = ptr::null_mut();
            (*rel).indexlist = ptr::null_mut();
            (*rel).cheapest_startup_path = ptr::null_mut();
            (*rel).cheapest_total_path = ptr::null_mut();
            (*rel).baserestrictinfo =
                pg::list_concat(pg::list_copy((*rel).baserestrictinfo), arg3 as usize as *const pg::List);
            let orig_ix = (*orig).indexlist;
            if !orig_ix.is_null() {
                let len = (*orig_ix).length as usize;
                let cells = (*orig_ix).elements;
                for i in 0..len {
                    let ix = (*cells.add(i)).ptr_value.cast::<pg::IndexOptInfo>();
                    let o = alloc_copy(ix);
                    (*o).rel = rel;
                    (*rel).indexlist = pg::lappend((*rel).indexlist, o.cast());
                }
            }
            let root = arg4.cast::<pg::PlannerInfo>();
            pg::set_baserel_size_estimates(root, rel);
            pg::check_index_predicates(root, rel);
            *out = u_ptr(rel);
            return;
        }
        if arg2 == 4 {
            let orig_ix = arg0 as usize as *const pg::IndexOptInfo;
            let rr = alloc_copy((*orig_ix).rel);
            let ri = alloc_copy(orig_ix);
            let rinfo = arg3 as usize as *mut pg::RestrictInfo;
            let ic = alloc_node::<pg::IndexClause>(pg::NodeTag::T_IndexClause);
            (*ic).rinfo = rinfo;
            (*ic).indexquals = list_make1(rinfo.cast());
            (*ri).rel = rr;
            (*ri).indrestrictinfo = pg::lappend(pg::list_copy((*ri).indrestrictinfo), rinfo.cast());
            (*rr).baserestrictinfo = pg::lappend(pg::list_copy((*rr).baserestrictinfo), rinfo.cast());
            let min_rows = (*rr).rows.min(f64::from_bits(arg5));
            (*rr).rows = pg::clamp_row_est(min_rows);
            let path = pg::create_index_path(
                arg4.cast(),
                ri,
                list_make1(ic.cast()),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                pg::ScanDirection::ForwardScanDirection,
                false,
                ptr::null_mut(),
                1.0,
                false,
            );
            *out = p2(out, u_ptr(path), (*rr).baserestrictcost.per_tuple.to_bits());
            return;
        }
        if arg2 == 1 {
            let c = alloc_copy(arg0 as usize as *const pg::OpExpr);
            (*c).args = arg3 as usize as *mut pg::List;
            *out = u_ptr(c);
            return;
        }
        let sa = if arg2 == 0 && arg0 != 0 {
            alloc_copy(arg0 as usize as *const pg::ScalarArrayOpExpr)
        } else {
            let s = alloc_node::<pg::ScalarArrayOpExpr>(pg::NodeTag::T_ScalarArrayOpExpr);
            (*s).opno = arg0 as pg::Oid;
            (*s).opfuncid = if arg2 == 2 { pg::get_opcode(arg0 as pg::Oid) } else { 0 };
            (*s).useOr = true;
            (*s).inputcollid = arg3 as pg::Oid;
            (*s).location = -1;
            s
        };
        (*sa).args = if arg2 == 2 { arg4.cast() } else { arg3 as usize as *mut pg::List };
        *out = u_ptr(sa);
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_state(
    arg0: *mut c_void,
    arg1: u64,
    arg2: u64,
    arg3: *mut c_void,
    arg4: u64,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = match arg1 {
            3 => {
                let ps = arg0.cast::<pg::PlanState>();
                let plan = (*ps).plan;
                if (*plan).type_ == pg::NodeTag::T_IndexScan {
                    let is = plan.cast::<pg::IndexScan>();
                    let iss = arg0.cast::<pg::IndexScanState>();
                    p2(
                        out,
                        u_ptr(pg::list_concat_copy((*is).indexqualorig, (*plan).qual)),
                        u_ptr(pg::RelationGetIndexPredicate((*iss).iss_RelationDesc)),
                    )
                } else {
                    let ios = plan.cast::<pg::IndexOnlyScan>();
                    let ioss = arg0.cast::<pg::IndexOnlyScanState>();
                    let left = pg::list_concat_copy((*ios).indexqual, (*ios).recheckqual);
                    let right = pg::list_concat_copy((*ios).indexorderby, (*plan).qual);
                    p2(
                        out,
                        u_ptr(pg::list_concat(left, right)),
                        u_ptr(pg::RelationGetIndexPredicate((*ioss).ioss_RelationDesc)),
                    )
                }
            }
            5 => {
                let plan = arg0.cast::<pg::Plan>();
                (*plan).qual = pg::lappend((*plan).qual, arg2 as usize as *mut c_void);
                0
            }
            0 => {
                let plan = &*arg0.cast::<pg::Plan>();
                p4(out, u_ptr(plan.targetlist), u_ptr(plan.lefttree), u_ptr(plan.righttree), u_ptr(plan.qual))
            }
            1 => {
                let plan = arg0.cast::<pg::Plan>();
                if (*plan).type_ == pg::NodeTag::T_SubqueryScan {
                    u_ptr((*plan.cast::<pg::SubqueryScan>()).subplan)
                } else if (*plan).type_ == pg::NodeTag::T_Append {
                    u_ptr((*plan.cast::<pg::Append>()).appendplans)
                } else {
                    u64::from((*plan.cast::<pg::Join>()).jointype.0)
                }
            }
            2 => {
                let ps = &*arg0.cast::<pg::PlanState>();
                p2(out, u_ptr(ps.plan), u_ptr(ps.chgParam))
            }
            4 => {
                let css = arg0.cast::<pg::CustomScanState>();
                p2(out, u_ptr(&raw const (*css).ss.ps), u_ptr((*css).custom_ps))
            }
            6 => {
                let fs = &*arg0.cast::<pg::FieldSelect>();
                p2(out, u_ptr(fs.arg), i64::from(fs.fieldnum) as u64)
            }
            7 => u_ptr((*arg0.cast::<pg::NullIfExpr>()).args),
            _ => {
                let name = if !arg3.is_null() { pg::pstrdup(arg3.cast()) } else { ptr::null_mut() };
                u_ptr(pg::makeTargetEntry(arg0.cast(), arg2 as pg::AttrNumber, name, arg4 != 0))
            }
        };
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_make(
    arg0: u64,
    arg1: u64,
    arg2: u64,
    arg3: u64,
    arg4: u64,
    arg5: u64,
    arg6: *mut c_void,
    arg7: u64,
    arg8: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        *out = match arg0 {
            0 => {
                let v = arg1 as usize as *mut pg::Var;
                if arg2 != 0 {
                    (*v).varno = arg3 as i32;
                    (*v).varnosyn = arg3 as pg::Index;
                }
                if arg4 != 0 {
                    (*v).varattno = arg5 as pg::AttrNumber;
                    (*v).varattnosyn = arg5 as pg::AttrNumber;
                }
                if !arg6.is_null() {
                    (*v).varlevelsup = arg7 as pg::Index;
                }
                (*v).varnullingrels = ptr::null_mut();
                0
            }
            4 => {
                let rte = arg1 as usize as *mut pg::RangeTblEntry;
                match arg2 {
                    5 => {
                        (*rte).rtekind = pg::RTEKind::RTE_SUBQUERY;
                        (*rte).relid = 0;
                        (*rte).perminfoindex = 0;
                        (*rte).subquery = ptr::null_mut();
                        (*rte).lateral = false;
                        0
                    }
                    0 => {
                        (*rte).ctelevelsup = (*rte).ctelevelsup.wrapping_add(arg3 as pg::Index);
                        0
                    }
                    1 => {
                        (*rte).securityQuals = ptr::null_mut();
                        0
                    }
                    2 => {
                        (*rte).functions = arg3 as usize as *mut pg::List;
                        0
                    }
                    3 => {
                        (*rte).perminfoindex = arg3 as pg::Index;
                        0
                    }
                    4 => {
                        (*rte).inFromCl = arg3 != 0;
                        0
                    }
                    6 => u_ptr((*rte).joinaliasvars),
                    _ => u_ptr((*rte).eref),
                }
            }
            6 => {
                let q = arg1 as usize as *mut pg::Query;
                match arg2 {
                    0 => (*q).rtable = arg3 as usize as *mut pg::List,
                    1 => (*q).rteperminfos = arg3 as usize as *mut pg::List,
                    2 => (*q).jointree = arg3 as usize as *mut pg::FromExpr,
                    3 => (*q).targetList = arg3 as usize as *mut pg::List,
                    4 => (*q).sortClause = arg3 as usize as *mut pg::List,
                    5 => (*q).distinctClause = arg3 as usize as *mut pg::List,
                    6 => (*q).groupClause = arg3 as usize as *mut pg::List,
                    7 => (*q).hasDistinctOn = arg3 != 0,
                    8 => (*q).limitCount = arg3 as usize as *mut pg::Node,
                    9 => (*q).limitOffset = arg3 as usize as *mut pg::Node,
                    10 => (*(*q).jointree).quals = arg3 as usize as *mut pg::Node,
                    _ => {
                        (*q).windowClause = arg3 as usize as *mut pg::List;
                        (*q).hasWindowFuncs = arg4 != 0;
                    }
                }
                0
            }
            8 => ile_make_expression(arg1, arg2, arg3, arg4, arg5, u_ptr(arg6), arg7, u_ptr(arg8), out),
            1 => {
                let phv = &*(arg1 as usize as *const pg::PlaceHolderVar);
                p3(out, u64::from(phv.phnullingrels.is_null()), u64::from(phv.phlevelsup), u_ptr(phv.phexpr))
            }
            3 => {
                let ic = &*(arg1 as usize as *const pg::IndexClause);
                p3(out, ic.indexcol as u64, u64::from(ic.lossy), u_ptr(ic.indexquals))
            }
            5 => {
                let fe = arg1 as usize as *mut pg::FuncExpr;
                let loc = if arg2 != 0 {
                    (*fe).location = -1;
                    -1
                } else {
                    (*fe).location
                };
                i64::from(loc) as u64
            }
            7 => {
                let te = arg1 as usize as *mut pg::TargetEntry;
                match arg2 {
                    0 => {
                        (*te).expr = arg3 as usize as *mut pg::Expr;
                        0
                    }
                    1 => {
                        (*te).resno = arg3 as pg::AttrNumber;
                        0
                    }
                    _ => u_ptr((*te).resname),
                }
            }
            9 => {
                let sj = &*(arg1 as usize as *const pg::SpecialJoinInfo);
                let comm = bms_is_empty(sj.commute_above_l)
                    && bms_is_empty(sj.commute_above_r)
                    && bms_is_empty(sj.commute_below_l)
                    && bms_is_empty(sj.commute_below_r);
                p6(
                    out,
                    u64::from(sj.jointype.0),
                    u_ptr(sj.syn_righthand),
                    u_ptr(sj.min_righthand),
                    u_ptr(sj.min_lefthand),
                    u64::from(sj.ojrelid),
                    u64::from(comm),
                )
            }
            10 => {
                let ec = arg1 as usize as *const pg::EquivalenceClass;
                let eq = crate::plan::join::search::exports::sift_agg_ec_equates(
                    sift_pg_base::pg::borrow::PgRef::from_raw(ec.cast_mut()),
                );
                p4(out, u64::from((*ec).ec_broken), u_ptr((*ec).ec_opfamilies), u64::from(eq), u_ptr((*ec).ec_members))
            }
            11 => {
                let root = &*(arg1 as usize as *const pg::PlannerInfo);
                let rel1 = if !root.simple_rel_array.is_null() && root.simple_rel_array_size > 1 {
                    *root.simple_rel_array.add(1)
                } else {
                    ptr::null_mut()
                };
                p6(
                    out,
                    u_ptr(root.outer_join_rels),
                    u_ptr(root.placeholder_list),
                    u_ptr(root.processed_tlist),
                    u_ptr(root.join_info_list),
                    u_ptr(root.upper_targets[pg::UpperRelationKind::UPPERREL_FINAL.0 as usize]),
                    u_ptr(rel1),
                )
            }
            12 => {
                let ix = &*(arg1 as usize as *const pg::IndexOptInfo);
                p3(out, u_ptr(ix.sortopfamily), u_ptr(ix.reverse_sort), u_ptr(ix.nulls_first))
            }
            13 => {
                let ri = &*(arg1 as usize as *const pg::RestrictInfo);
                let flags =
                    u64::from(ri.has_clone) | (u64::from(ri.is_clone) << 1) | (u64::from(ri.is_pushed_down) << 2);
                p4(out, u_ptr(ri.clause), u_ptr(ri.required_relids), u64::from(ri.pseudoconstant), flags)
            }
            _ => {
                let bt = &*(arg1 as usize as *const pg::BooleanTest);
                p2(out, u64::from(bt.booltesttype.0), u_ptr(bt.arg))
            }
        };
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_superset(
    arg0: u64,
    arg1: *const pg::Bitmapset,
    arg2: *mut c_void,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    pg_try_status(err, || unsafe {
        let f: unsafe extern "C-unwind" fn(*const pg::Bitmapset, *mut c_void) -> *mut c_void =
            core::mem::transmute(arg0 as usize);
        *out = u_ptr(f(arg1, arg2));
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_ile_having(arg0: *const u8, out: *mut u64) -> SiftStatus {
    unsafe {
        let having_qual = *arg0.add(96).cast::<*mut pg::Node>();
        *out = u_ptr(having_qual);
    }
    SiftStatus::Ok
}
