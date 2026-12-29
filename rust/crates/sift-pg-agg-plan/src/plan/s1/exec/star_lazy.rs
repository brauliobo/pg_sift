use super::*;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::pack;
use crate::plan::host::{invoke, operations, pg};
pub fn starlazy_spec_fields(
    lazy: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    Ok((
        fd_ptr(lazy, FD_SIFTSTARLAZY_CX),
        fd_addr(lazy, FD_SIFTSTARLAZY_SPEC),
        fd_addr(lazy, FD_SIFTSTARLAZY_RD),
    ))
}
pub fn starlazy_col_to_key_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        out[1..4].copy_from_slice(&[
            (fd_addr(a0, FD_SIFTSTARLAZY_COL_TO_KEY)) as usize as u64,
            (fd_addr(a0, FD_SIFTSTARLAZY_SHARED_PAY_MAP)) as usize as u64,
            (fd_addr(a0, FD_SIFTSTARLAZY_MEMO)) as usize as u64,
        ]);
        let np = fd_get(a0, FD_SIFTSTARLAZY_NPAY);
        let sh = fd_get(a0, FD_SIFTSTARLAZY_SHARED_HIT);
        (np & 0xFFFF_FFFF) | (sh << 32)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn starlazy_memo_cap_fields(
    lazy: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    Ok([
        FD_SIFTSTARLAZY_MEMO_ARENA_USED,
        FD_SIFTSTARLAZY_MEMO_CAP,
        FD_SIFTSTARLAZY_MEMO_USED,
        FD_SIFTSTARLAZY_MEMO_ARENA,
    ]
    .map(|field| fd_addr(lazy, field)))
}
pub fn starlazy_shared_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let sh = fd_get(a0, FD_SIFTSTARLAZY_SHARED);
        let ob = fd_get(a0, FD_SIFTSTARLAZY_ORIG_BUDGET);
        let cr = fd_get(a0, FD_SIFTSTARLAZY_CAN_RANGE);
        let spm = fd_get(a0, FD_SIFTSTARLAZY_SHARED_PAY_MASK);
        out[1..4].copy_from_slice(&[
            (fd_addr(a0, FD_SIFTSTARLAZY_MEMO_ARENA_CAP)) as usize as u64,
            sh,
            ob,
        ]);
        cr | (spm << 32)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn cell_flags(a0: *mut sift_abi::PgNode, a1: u64) -> Result<u64, SiftError> {
    Ok(lazy::cell_flags(a0, a1)?)
}
pub fn compare_sort_key(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], u[1] = [a1, a2, a3, a4, a5], i = [10]);
    Ok(op_e(operations::star_exec, 3, ap)?.kind as u64)
}
pub fn write_payload(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<(), SiftError> {
    lazy::write_payload(a0, a1, a3, a2, a4)?;
    Ok(())
}
pub fn copy_tid(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    lazy::copy_tid(a0, a1)?;
    Ok(())
}
pub fn fetch_row_version(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0, a1], i = [7]);
    Ok(op_e(operations::star_exec, 3, ap)?.action)
}
pub fn starlazy_idx_col_fields(
    lazy: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    Ok([
        FD_SIFTSTARLAZY_PAY_ATTNUM,
        FD_SIFTSTARLAZY_IDX_COL,
        FD_SIFTSTARLAZY_KEY_EQ_PROC,
        FD_SIFTSTARLAZY_CONST_SKEY,
    ]
    .map(|field| fd_addr(lazy, field)))
}
pub fn lazy_probe_state(
    lazy: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 3], SiftError> {
    Ok([
        FD_SIFTSTARLAZY_PROBE_CX,
        FD_SIFTSTARLAZY_SNAPSHOT,
        FD_SIFTSTARLAZY_INDEX,
    ]
    .map(|field| fd_ptr(lazy, field)))
}
pub fn lazy_slot_state(
    lazy: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 4], SiftError> {
    Ok([
        FD_SIFTSTARLAZY_ECONTEXT,
        FD_SIFTSTARLAZY_SLOT,
        FD_SIFTSTARLAZY_BEST_SLOT,
        FD_SIFTSTARLAZY_QUAL,
    ]
    .map(|field| fd_ptr(lazy, field)))
}
pub fn btree_strategy_function(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    pack!(ap, p = [a0], u[1] = [a1, a2, a3], i = [3]);
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
pub fn rescan(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    i1: i64,
) -> Result<(), SiftError> {
    lazy::rescan(a0, a1, a2, i1)?;
    Ok(())
}
pub fn next_slot(a0: *mut sift_abi::PgNode, a1: u64, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::next_slot(a0, a1, a2)?)
}
pub fn int_key(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(a0, a1) as u64)
}
pub fn save_tid(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    lazy::save_tid(a0)?;
    Ok(())
}
pub fn on_reset(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    let _ = pg::on_reset(a0, a2, a1)?;
    Ok(())
}
pub fn set_starlazy_spec_qual_nodes_fields(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    fd_set_ptr(a0, FD_SIFTSTARLAZY_SPEC_QUAL_NODES, a1);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_QUAL, a2);
    fd_set(a0, FD_SIFTSTARLAZY_SHARED, a3);
    fd_set(a0, FD_SIFTSTARLAZY_SHARED_HIT, u64::from(a4 != 0));
    fd_set(a0, FD_SIFTSTARLAZY_SHARED_PAY_MASK, a5 & 0xFFFF_FFFF);
    Ok(())
}
pub fn star_lazy_resolve_ios_var(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(
        unsafe { sift_star_lazy_resolve_ios_var((a0).cast(), (a1).cast()) }
            .map(|p| p.cast::<sift_abi::PgNode>())?,
    )
}
pub fn allocate(a1: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(lazy::allocate(a1).map(|ptr| ptr)?)
}
pub fn star_read_of(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    i1: i64,
) -> Result<(), SiftError> {
    invoke::void_ptr_int_u64_ptr(
        sift_star_read_of as *mut sift_abi::PgNode,
        a0,
        i1 as u64,
        a1,
        a2,
    )?;
    Ok(())
}
pub fn lookup_skip_unsafe(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(invoke::bool_ptr_bool_ptr(
        agg_lookup_skip_unsafe as *mut sift_abi::PgNode,
        a0,
        u64::from(a1 != 0),
        a2,
    )?)
}
pub fn set_planstate_state_fields(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: u64,
) -> Result<(), SiftError> {
    let snap = fd_ptr(field_pointer(a4, FD_PLANSTATE_STATE), FD_ESTATE_ES_SNAPSHOT);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_CX, a1);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_DIM_CX, a2);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_PROBE_CX, a3);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_SNAPSHOT, snap);
    fd_set(a0, FD_SIFTSTARLAZY_ORIG_BUDGET, a5);
    Ok(())
}
pub fn set_starlazy_npay(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(), SiftError> {
    fd_set(a0, FD_SIFTSTARLAZY_NPAY, a1);
    Ok(())
}
pub fn planstate_plan_fields(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        let pt = node_tags(pl, false).2;
        let tag: u64 = match pt {
            18 => 1,
            19 => 2,
            17 => 3,
            25 => 4,
            3 => 5,
            30 => 6,
            5 | 6 => 7,
            8 => 8,
            41 => 9,
            7 => 10,
            42 => 11,
            _ => 0,
        };
        let mut fl = u64::from(fd_get(pl, FD_PLAN_QUAL) != 0);
        if tag == 5 && fd_get(pl, FD_JOIN_JOINTYPE) == 0 && fd_get(pl, FD_JOIN_JOINQUAL) == 0 {
            fl |= 2;
        }
        if tag == 6 {
            let lo = fd_get(pl, FD_LIMIT_LIMITOFFSET);
            let lc = fd_ptr(pl, FD_LIMIT_LIMITCOUNT);
            let lop = fd_get(pl, FD_LIMIT_LIMITOPTION);
            if lo == 0 && lop == 0 && !lc.is_null() && node_tags(lc, false).1 == 7 {
                let ct = fd_get(lc, FD_CONST_CONSTTYPE);
                let nl = fd_get(lc, FD_CONST_CONSTISNULL);
                let cv = fd_get(lc, FD_CONST_CONSTVALUE);
                if ct == 20 && nl == 0 && cv == 1 {
                    fl |= 4;
                }
            }
        }
        if tag == 8 && fd_get(pl, FD_RESULT_RESCONSTANTQUAL) != 0 {
            fl |= 8;
        }
        let is_sqs = node_tags(a0, false).2 == 34;
        out[1..3].copy_from_slice(&[
            fd_get(a0, FD_PLANSTATE_LEFTTREE),
            fd_get(a0, FD_PLANSTATE_RIGHTTREE),
        ]);
        out[3] = if is_sqs {
            fd_get(a0, FD_SUBQUERYSCANSTATE_SUBPLAN)
        } else {
            0
        };
        tag | (fl << 8)
            | ((if is_sqs {
                fd_get(pl, FD_SCAN_SCANRELID)
            } else {
                0
            }) << 16)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn outer_keeps_cubes(a0: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarBuild::default();
    pack!(ap, p = [a0], i = [3]);
    Ok(op_e(operations::star_build, 6, ap)?.action)
}
pub fn star_lazy_planstate_plan_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        out[1..3].copy_from_slice(&[
            fd_get(pl, FD_NL_NESTPARAMS),
            fd_get(a0, FD_SCANSTATE_SS_CURRENTRELATION),
        ]);
        fd_get(pl, FD_SCAN_SCANRELID)
    };
    Ok((out[0], out[1], out[2]))
}
pub fn star_lazy_planstate_plan_fields_1_3(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        let mut index_scan = |relation: u16, fields: [u16; 3]| {
            let [first, second, direction] = fields.map(|field| fd_get(pl, field));
            out[1..].copy_from_slice(&[first, second, direction as u32 as u64]);
            fd_get(a0, relation)
        };
        let pt = node_tags(pl, false).2;
        if pt == 19 {
            Ok(index_scan(
                FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC,
                [
                    FD_INDEXONLYSCAN_INDEXQUAL,
                    FD_INDEXONLYSCAN_INDEXTLIST,
                    FD_INDEXONLYSCAN_INDEXORDERDIR,
                ],
            ))
        } else if pt == 18 {
            Ok(index_scan(
                FD_INDEXSCANSTATE_ISS_RELATIONDESC,
                [
                    FD_INDEXSCAN_INDEXQUALORIG,
                    FD_PLAN_QUAL,
                    FD_INDEXSCAN_INDEXORDERDIR,
                ],
            ))
        } else if pt == 25 {
            let bmo = fd_get(pl, FD_BITMAPHEAPSCAN_BITMAPQUALORIG);
            let q = fd_get(pl, FD_PLAN_QUAL);
            let lt = field_pointer(a0, FD_PLANSTATE_LEFTTREE);
            out[1..3].copy_from_slice(&[bmo, q]);
            out[3] = if !lt.is_null() && node_tags(lt, false).2 == 38 {
                fd_get(lt, FD_BITMAPINDEXSCANSTATE_BISS_RELATIONDESC)
            } else {
                0
            };
            Ok(0)
        } else {
            out[2] = fd_get(pl, FD_PLAN_QUAL);
            Ok(0)
        }
    };
    out[0] = value?;
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn star_lazy_rewrite_ios_expr(a0: u64, a1: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(unsafe {
        sift_star_lazy_rewrite_ios_expr(
            (a0 as usize as *mut sift_abi::PgNode).cast(),
            (a1 as usize as *mut sift_abi::PgNode).cast(),
        )
    }
    .map(|p| p.cast::<sift_abi::PgNode>())?)
}
pub fn type_cache(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_cache(a0, 1)?;
    Ok(ap.eq)
}
pub fn var_attno(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pno = fd_get(a0, FD_NESTLOOPPARAM_PARAMNO);
        let pv = fd_ptr(a0, FD_NESTLOOPPARAM_PARAMVAL);
        out[1] = read::var_attno(pv);
        pno as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn heap_size(a0: *mut sift_abi::PgNode) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], i = [2]);
        let r = op_e(operations::star_exec, 2, ap)?;
        out[1] = r.rows.to_bits();
        r.value
    };
    Ok((out[0], out[1]))
}
pub fn star_lazy_planstate_plan_fields_1_6(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        out[1] = fd_get(pl, FD_UNIQUE_UNIQCOLIDX);
        fd_get(pl, FD_UNIQUE_NUMCOLS) as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn star_lazy_planstate_plan_fields_1_4(
    a0: *mut sift_abi::PgNode,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0, FD_PLANSTATE_PLAN);
        let nc = fd_get(pl, FD_SORT_NUMCOLS);
        let ci = fd_get(pl, FD_SORT_SORTCOLIDX);
        let ops = fd_get(pl, FD_SORT_SORTOPERATORS);
        let col = fd_get(pl, FD_SORT_COLLATIONS);
        out[1..4].copy_from_slice(&[ci, ops, col]);
        nc as u32 as u64
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn close(a0: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    lazy::close(a0)?;
    Ok(())
}
pub fn index_shape(
    a0: *mut sift_abi::PgNode,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [core::ptr::null_mut(); 4];

    out[0] = scan_state(a0, 2)
        .map(|part| {
            out = part;
            part[0]
        })?
        .cast();
    Ok((out[0].cast(), out[1].cast(), out[2].cast(), out[3].cast()))
}
pub fn set_starlazy_can_range_fields(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
) -> Result<(), SiftError> {
    fd_set(a0, FD_SIFTSTARLAZY_CAN_RANGE, 1);
    fd_set(a0, FD_SIFTSTARLAZY_RANGE_GE_PROC, a1);
    fd_set(a0, FD_SIFTSTARLAZY_RANGE_LE_PROC, a2);
    Ok(())
}
pub fn initialize(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a4: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(lazy::initialize(a0, a1, a4).map(|ptr| ptr)?)
}
pub fn tle_by_resno(
    a0: *mut sift_abi::PgNode,
    a1: u64,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(pg::ast_tle_by_resno(
        field_pointer(field_pointer(a0, FD_PLANSTATE_PLAN), FD_PLAN_TARGETLIST),
        a1 as i64,
    ))
}
pub fn index_expressions(a0: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    let mut out = [core::ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0], i = [2]);
        let r = op_e(operations::star_exec, 2, ap)?;
        out[1] = r.slot.cast();
        r.output.cast()
    };
    Ok(out[1].cast())
}
pub fn star_lazy_match_const_col(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    Ok(unsafe {
        sift_star_lazy_match_const_col(
            (a0).cast(),
            (a1) as i32,
            (a2).cast(),
            (a3) as u32,
            (a4).cast(),
            (a5).cast(),
        )
    }
    .map(u64::from)?)
}
pub fn strategy(a0: u64, a1: *mut sift_abi::PgNode, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::strategy(a1, a0, a2)?)
}
pub fn star_lazy_planstate_plan_fields_1_5(
    a0: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    Ok(fd_ptr(
        field_pointer(a0, FD_PLANSTATE_PLAN),
        FD_SORT_NULLSFIRST,
    ))
}
pub fn sort_support(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
) -> Result<(), SiftError> {
    lazy::sort_support(a0, a1, a2, a3, a4)?;
    Ok(())
}
pub fn set_starlazy_heap_fields(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
) -> Result<(), SiftError> {
    fd_set_ptr(a0, FD_SIFTSTARLAZY_HEAP, a1);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_INDEX, a2);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_LIMIT_PS, a3);
    fd_set_ptr(a0, FD_SIFTSTARLAZY_ISS_PS, a4);
    fd_set(a0, FD_SIFTSTARLAZY_CLOSE_INDEX, 0);
    Ok(())
}
pub fn implied(a0: *mut sift_abi::PgNode, a1: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    Ok(pg::ast_implied(a0, a1, 0)?)
}
pub fn init_scan_key(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: *mut sift_abi::PgNode,
    i2: i64,
) -> Result<(), SiftError> {
    lazy::scan_key(a0, a5, a1, a2, a3, a4, i2)?;
    Ok(())
}
pub fn match_index_keys(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    a5: *mut sift_abi::PgNode,
    i2: i64,
    i3: i64,
) -> Result<u64, SiftError> {
    unsafe {
        sift_star_lazy_match_index_keys_at(
            (a0).cast(),
            (a1) as i32,
            (a2) as i32,
            (a3).cast(),
            (a4).cast(),
            (a5).cast(),
            ((i2 as u64) as usize as *mut sift_abi::PgNode).cast(),
            ((i3 as u64) as usize as *mut sift_abi::PgNode).cast(),
        )
    }
    .map(u64::from)
}
pub fn set_lazy_index(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: u64,
    a5: *mut sift_abi::PgNode,
    i2: i64,
) -> Result<(), SiftError> {
    unsafe {
        sift_star_lazy_set_index(
            (a0).cast(),
            (a1).cast(),
            (a2).cast(),
            (a3).cast(),
            (a4) as i32,
            (a5).cast(),
            (i2 as u64) as i32,
        )
    }?;
    Ok(())
}
