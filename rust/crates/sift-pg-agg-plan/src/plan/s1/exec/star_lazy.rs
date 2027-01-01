use super::*;
use crate::pg::NodeOpt;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer};
use crate::plan::host::exec::leaf::lazy;
use crate::plan::host::inlines::pack;
use crate::plan::host::{operations, pg};
use sift_abi::PgNode;
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
pub fn starlazy_col_to_key_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let np = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_NPAY);
    let sh = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED_HIT);
    Ok((
        (np & 0xFFFF_FFFF) | (sh << 32),
        (fd_addr(a0.as_ptr(), FD_SIFTSTARLAZY_COL_TO_KEY)) as usize as u64,
        (fd_addr(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED_PAY_MAP)) as usize as u64,
        (fd_addr(a0.as_ptr(), FD_SIFTSTARLAZY_MEMO)) as usize as u64,
    ))
}
pub fn starlazy_shared_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let sh = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED);
    let ob = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_ORIG_BUDGET);
    let cr = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_CAN_RANGE);
    let spm = fd_get(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED_PAY_MASK);
    Ok((cr | (spm << 32), (fd_addr(a0.as_ptr(), FD_SIFTSTARLAZY_MEMO_ARENA_CAP)) as usize as u64, sh, ob))
}
pub fn compare_sort_key(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64, a4: u64, a5: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [a1, a2, a3, a4, a5], i = [10]);
    Ok(op_e(operations::star_exec, 3, ap)?.kind as u64)
}
pub fn fetch_row_version(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr(), a1.as_ptr()], i = [7]);
    Ok(op_e(operations::star_exec, 3, ap)?.action)
}
pub fn btree_strategy_function(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarExec::default();
    pack!(ap, p = [a0.as_ptr()], u[1] = [a1, a2, a3], i = [3]);
    Ok(op_e(operations::star_exec, 2, ap)?.action)
}
pub fn set_starlazy_spec_qual_nodes_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: u64,
    a4: u64,
    a5: u64,
) -> Result<(), SiftError> {
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_SPEC_QUAL_NODES, a1.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_QUAL, a2.as_ptr());
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED, a3);
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED_HIT, u64::from(a4 != 0));
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_SHARED_PAY_MASK, a5 & 0xFFFF_FFFF);
    Ok(())
}
pub fn set_planstate_state_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
    a5: u64,
) -> Result<(), SiftError> {
    let snap = fd_ptr(field_pointer(a4.as_ptr(), FD_PLANSTATE_STATE), FD_ESTATE_ES_SNAPSHOT);
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_CX, a1.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_DIM_CX, a2.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_PROBE_CX, a3.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_SNAPSHOT, snap);
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_ORIG_BUDGET, a5);
    Ok(())
}
pub fn planstate_plan_fields(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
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
        let is_sqs = node_tags(a0.as_ptr(), false).2 == 34;
        out[1..3].copy_from_slice(&[
            fd_get(a0.as_ptr(), FD_PLANSTATE_LEFTTREE),
            fd_get(a0.as_ptr(), FD_PLANSTATE_RIGHTTREE),
        ]);
        out[3] = if is_sqs { fd_get(a0.as_ptr(), FD_SUBQUERYSCANSTATE_SUBPLAN) } else { 0 };
        tag | (fl << 8) | ((if is_sqs { fd_get(pl, FD_SCAN_SCANRELID) } else { 0 }) << 16)
    };
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn outer_keeps_cubes(a0: NodeOpt<'_>) -> Result<u64, SiftError> {
    let mut ap = operations::ApStarBuild::default();
    pack!(ap, p = [a0.as_ptr()], i = [3]);
    Ok(op_e(operations::star_build, 6, ap)?.action)
}
pub fn scan_rel_fields(scan: NodeOpt<'_>) -> (u32, u64) {
    let relid = fd_get(field_pointer(scan.as_ptr(), FD_PLANSTATE_PLAN), FD_SCAN_SCANRELID);
    (relid as u32, fd_get(scan.as_ptr(), FD_SCANSTATE_SS_CURRENTRELATION))
}
pub fn star_lazy_planstate_plan_fields_1_3(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];

    let value: Result<u64, SiftError> = {
        let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
        let mut index_scan = |relation: u16, fields: [u16; 3]| {
            let [first, second, direction] = fields.map(|field| fd_get(pl, field));
            out[1..].copy_from_slice(&[first, second, direction as u32 as u64]);
            fd_get(a0.as_ptr(), relation)
        };
        let pt = node_tags(pl, false).2;
        if pt == 19 {
            Ok(index_scan(
                FD_INDEXONLYSCANSTATE_IOSS_RELATIONDESC,
                [FD_INDEXONLYSCAN_INDEXQUAL, FD_INDEXONLYSCAN_INDEXTLIST, FD_INDEXONLYSCAN_INDEXORDERDIR],
            ))
        } else if pt == 18 {
            Ok(index_scan(
                FD_INDEXSCANSTATE_ISS_RELATIONDESC,
                [FD_INDEXSCAN_INDEXQUALORIG, FD_PLAN_QUAL, FD_INDEXSCAN_INDEXORDERDIR],
            ))
        } else if pt == 25 {
            let bmo = fd_get(pl, FD_BITMAPHEAPSCAN_BITMAPQUALORIG);
            let q = fd_get(pl, FD_PLAN_QUAL);
            let lt = field_pointer(a0.as_ptr(), FD_PLANSTATE_LEFTTREE);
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
pub fn type_cache(a0: u64) -> Result<u64, SiftError> {
    let ap = pg::type_cache(a0, 1)?;
    Ok(ap.eq)
}
pub fn var_attno(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pno = fd_get(a0.as_ptr(), FD_NESTLOOPPARAM_PARAMNO);
        let pv = fd_ptr(a0.as_ptr(), FD_NESTLOOPPARAM_PARAMVAL);
        out[1] = read::var_attno(pv);
        pno as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn heap_size(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = operations::ApStarExec::default();
    out[0] = {
        pack!(ap, p = [a0.as_ptr()], i = [2]);
        let r = op_e(operations::star_exec, 2, ap)?;
        out[1] = r.rows.to_bits();
        r.value
    };
    Ok((out[0], out[1]))
}
pub fn star_lazy_planstate_plan_fields_1_6(a0: NodeOpt<'_>) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];

    out[0] = {
        let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
        out[1] = fd_get(pl, FD_UNIQUE_UNIQCOLIDX);
        fd_get(pl, FD_UNIQUE_NUMCOLS) as u32 as u64
    };
    Ok((out[0], out[1]))
}
pub fn star_lazy_planstate_plan_fields_1_4(a0: NodeOpt<'_>) -> Result<(u64, u64, u64, u64), SiftError> {
    let pl = field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN);
    let nc = fd_get(pl, FD_SORT_NUMCOLS);
    let ci = fd_get(pl, FD_SORT_SORTCOLIDX);
    let ops = fd_get(pl, FD_SORT_SORTOPERATORS);
    let col = fd_get(pl, FD_SORT_COLLATIONS);
    Ok((nc as u32 as u64, ci, ops, col))
}
#[derive(Debug)]
pub struct LazyIndexKeys<'a> {
    pub usable: bool,
    pub keys: &'a [i16],
    pub options: &'a [i16],
    pub collations: &'a [u32],
}
pub fn index_shape(index: NodeOpt<'_>) -> Result<LazyIndexKeys<'_>, SiftError> {
    use crate::guard::opt_slice;
    let r = scan_state(index, 2)?;
    let n = r.action as u32 as usize;
    unsafe {
        Ok(LazyIndexKeys {
            usable: r.action >> 32 != 0,
            keys: opt_slice(r.state.cast(), n),
            options: opt_slice(r.input.cast(), n),
            collations: opt_slice(r.context.cast(), n),
        })
    }
}
pub fn set_starlazy_can_range_fields(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<(), SiftError> {
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_CAN_RANGE, 1);
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_RANGE_GE_PROC, a1);
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_RANGE_LE_PROC, a2);
    Ok(())
}
pub fn index_expressions<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(scan_state(a0, 2)?.slot.cast()) })
}
pub fn set_starlazy_heap_fields(
    a0: NodeOpt<'_>,
    a1: NodeOpt<'_>,
    a2: NodeOpt<'_>,
    a3: NodeOpt<'_>,
    a4: NodeOpt<'_>,
) -> Result<(), SiftError> {
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_HEAP, a1.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_INDEX, a2.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_LIMIT_PS, a3.as_ptr());
    fd_set_ptr(a0.as_ptr(), FD_SIFTSTARLAZY_ISS_PS, a4.as_ptr());
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_CLOSE_INDEX, 0);
    Ok(())
}
pub fn int_key(a0: u64, a1: u64) -> Result<u64, SiftError> {
    Ok(crate::plan::host::inlines::sift_int_key(a0, a1) as u64)
}
pub fn star_lazy_rewrite_ios_expr<'pg>(memory: McxtRef<'pg>, a0: u64, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    memory.switch(|| {
        let result: *mut PgNode = unsafe {
            sift_star_lazy_rewrite_ios_expr(
                PgRef::from_raw(crate::pg::node_ptr(a0).cast()),
                crate::pg::node_ptr(a1).cast(),
            )
        }
        .map(|p| p.cast::<PgNode>())?;
        Ok(unsafe { PgRef::from_raw(result) })
    })
}
pub fn starlazy_spec_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<(NodeOpt<'pg>, NodeOpt<'pg>, NodeOpt<'pg>), SiftError> {
    Ok(unsafe {
        (
            PgRef::from_raw(fd_ptr(lazy.as_ptr(), FD_SIFTSTARLAZY_CX)),
            PgRef::from_raw(fd_addr(lazy.as_ptr(), FD_SIFTSTARLAZY_SPEC)),
            PgRef::from_raw(fd_addr(lazy.as_ptr(), FD_SIFTSTARLAZY_RD)),
        )
    })
}
pub fn starlazy_memo_cap_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    Ok([
        FD_SIFTSTARLAZY_MEMO_ARENA_USED,
        FD_SIFTSTARLAZY_MEMO_CAP,
        FD_SIFTSTARLAZY_MEMO_USED,
        FD_SIFTSTARLAZY_MEMO_ARENA,
    ]
    .map(|field| fd_addr(lazy.as_ptr(), field))
    .map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn cell_flags(a0: NodeOpt<'_>, a1: u64) -> Result<u64, SiftError> {
    Ok(lazy::cell_flags(a0, a1)?)
}
pub fn write_payload(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, a3: NodeOpt<'_>, a4: u64) -> Result<(), SiftError> {
    lazy::write_payload(a0, a1, a3, a2, a4)?;
    Ok(())
}
pub fn copy_tid(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::copy_tid(a0.as_ptr(), a1.as_ptr())?;
    Ok(())
}
pub fn starlazy_idx_col_fields<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    Ok([FD_SIFTSTARLAZY_PAY_ATTNUM, FD_SIFTSTARLAZY_IDX_COL, FD_SIFTSTARLAZY_KEY_EQ_PROC, FD_SIFTSTARLAZY_CONST_SKEY]
        .map(|field| fd_addr(lazy.as_ptr(), field))
        .map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn lazy_probe_state<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 3], SiftError> {
    Ok([FD_SIFTSTARLAZY_PROBE_CX, FD_SIFTSTARLAZY_SNAPSHOT, FD_SIFTSTARLAZY_INDEX]
        .map(|field| fd_ptr(lazy.as_ptr(), field))
        .map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn lazy_slot_state<'pg>(lazy: NodeOpt<'pg>) -> Result<[NodeOpt<'pg>; 4], SiftError> {
    Ok([FD_SIFTSTARLAZY_ECONTEXT, FD_SIFTSTARLAZY_SLOT, FD_SIFTSTARLAZY_BEST_SLOT, FD_SIFTSTARLAZY_QUAL]
        .map(|field| fd_ptr(lazy.as_ptr(), field))
        .map(|ptr| unsafe { PgRef::from_raw(ptr) }))
}
pub fn rescan(a0: NodeOpt<'_>, a1: NodeOpt<'_>, a2: u64, i1: i64) -> Result<(), SiftError> {
    lazy::rescan(a0, a1, a2, i1)?;
    Ok(())
}
pub fn next_slot(a0: NodeOpt<'_>, a1: u64, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::next_slot(a0, a1, a2)?)
}
pub fn save_tid(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::save_tid(a0)?;
    Ok(())
}
pub fn star_lazy_resolve_ios_var<'pg>(a0: NodeOpt<'pg>, a1: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(
            {
                sift_star_lazy_resolve_ios_var(
                    PgRef::from_raw((a0.as_ptr()).cast()),
                    PgRef::from_raw((a1.as_ptr()).cast()),
                )
            }
            .map(|p| p.cast::<PgNode>())?,
        )
    })
}
pub fn allocate(memory: McxtRef<'_>) -> Result<PgRef<'_, PgNode>, SiftError> {
    unsafe { sift_pg_base::pg::planner::live(lazy::allocate(PgRef::from_raw(memory.as_ptr().cast()))?) }
}
pub fn set_starlazy_npay(a0: NodeOpt<'_>, a1: u64) -> Result<(), SiftError> {
    fd_set(a0.as_ptr(), FD_SIFTSTARLAZY_NPAY, a1);
    Ok(())
}
pub fn close(a0: NodeOpt<'_>) -> Result<(), SiftError> {
    lazy::close(a0.as_ptr())?;
    Ok(())
}
pub fn tle_by_resno<'pg>(a0: NodeOpt<'pg>, a1: u64) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe {
        PgRef::from_raw(pg::ast_tle_by_resno(
            field_pointer(field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN), FD_PLAN_TARGETLIST),
            a1 as i64,
        ))
    })
}
use core::mem::MaybeUninit;
use sift_cost::star::dim_cost::STAR_MAX_KEYS;
use sift_pg_sys::pg::ScanKeyData;
pub fn star_lazy_match_const_col(
    ix: NodeOpt<'_>,
    column: i32,
    expr: NodeOpt<'_>,
    rel: u32,
    quals: NodeOpt<'_>,
    key: &mut MaybeUninit<ScanKeyData>,
) -> Result<bool, SiftError> {
    unsafe {
        sift_star_lazy_match_const_col(ix.as_ptr().cast(), column, expr, rel, quals.as_ptr().cast(), key.as_mut_ptr())
    }
}
pub fn strategy(a0: u64, a1: NodeOpt<'_>, a2: u64) -> Result<u64, SiftError> {
    Ok(lazy::strategy(a1, a0, a2)?)
}
pub fn star_lazy_planstate_plan_fields_1_5<'pg>(a0: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    Ok(unsafe { PgRef::from_raw(fd_ptr(field_pointer(a0.as_ptr(), FD_PLANSTATE_PLAN), FD_SORT_NULLSFIRST)) })
}
pub fn sort_support(a0: NodeOpt<'_>, a1: u64, a2: u64, a3: u64, a4: u64) -> Result<(), SiftError> {
    lazy::sort_support(a0, a1, a2, a3, a4)?;
    Ok(())
}
pub fn implied(a0: NodeOpt<'_>, a1: NodeOpt<'_>) -> Result<u64, SiftError> {
    pg::ast_implied(a0.as_ptr(), a1.as_ptr(), 0)
}
pub fn init_scan_key(
    a0: NodeOpt<'_>,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: NodeOpt<'_>,
    i2: i64,
) -> Result<(), SiftError> {
    lazy::scan_key(a0, a5, a1, a2, a3, a4, i2)?;
    Ok(())
}
pub fn match_index_keys(
    ix: NodeOpt<'_>,
    offset: i32,
    attrs: &[i16],
    types: &[u32],
    collations: &[u32],
    columns: &mut [i16; STAR_MAX_KEYS],
    eq: &mut [u32; STAR_MAX_KEYS],
) -> Result<bool, SiftError> {
    unsafe {
        sift_star_lazy_match_index_keys_at(
            ix.as_ptr().cast(),
            offset,
            attrs.len() as i32,
            PgRef::from_raw(attrs.as_ptr().cast()),
            PgRef::from_raw(types.as_ptr().cast()),
            PgRef::from_raw(collations.as_ptr().cast()),
            PgRef::from_raw(columns.as_mut_ptr().cast()),
            PgRef::from_raw(eq.as_mut_ptr().cast()),
        )
    }
}
pub fn set_lazy_index(
    lazy: NodeOpt<'_>,
    ix: NodeOpt<'_>,
    columns: &[i16; STAR_MAX_KEYS],
    eq: &[u32; STAR_MAX_KEYS],
    keys: &mut [MaybeUninit<ScanKeyData>],
    dir: i32,
) -> Result<(), SiftError> {
    unsafe {
        sift_star_lazy_set_index(
            lazy.as_ptr().cast(),
            ix.as_ptr().cast(),
            PgRef::from_raw(columns.as_ptr().cast()),
            PgRef::from_raw(eq.as_ptr().cast()),
            keys.len() as i32,
            keys.as_mut_ptr().cast(),
            dir,
        )
    }
}
