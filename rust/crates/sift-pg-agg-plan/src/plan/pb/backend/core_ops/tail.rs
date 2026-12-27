#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::inlines::{host_op, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::pg_leaf;

pub(crate) fn array_column_stats(
    ix: *mut c_void,
    index: i64,
) -> Result<Option<pg_leaf::ApColumnStats>, SiftError> {
    read_fields!(
        ix,
        nc = FD_INDEXOPTINFO_NCOLUMNS,
        itl = FD_INDEXOPTINFO_INDEXTLIST,
        ik = FD_INDEXOPTINFO_INDEXKEYS,
        ioid = FD_INDEXOPTINFO_INDEXOID
    );
    if index < 0 || index >= nc as i64 {
        return Ok(None);
    }
    let te = list_ptr(u2p(itl), index);
    let expr = pg_leaf::expression_info(u2p(read::tle_expr(te)))?;
    if pg_leaf::type_is_array(expr.ty as u32)? == 0 {
        return Ok(None);
    }
    let att = crate::plan::host::client::arr_rw(u2p(ik), 4, index as u64, false, 1) as i64;
    let table = pg_leaf::index_relation(ioid, 0)?;
    if table == 0 || att <= 0 {
        return Ok(None);
    }
    let stats = pg_leaf::lookup_column_stats(table, att, 0)?;
    Ok((stats.found != 0).then_some(stats))
}

pub fn rel_open_close(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    if a.u[0] == 0 || a.u[0] == 2 {
        let ap = pg_leaf::table_open(a.u[1], 1)?;
        let rel = ap;
        let (ok, il, am) = if a.u[0] == 0 {
            let mut ra = SiftApArgs::default();
            host_op!(ra, scope_catalog, u = [1], p = [rel], i = [1])?;
            let il_a = pg_leaf::relation_indexes(rel)?;
            (true, il_a, ra.u[0])
        } else {
            let relation_info = inspect::relation_info(rel);
            let natts = relation_info.natts as i64;
            let mut ok = false;
            if a.i[0] > 0 && a.i[0] <= natts {
                let relation_attr = inspect::relation_attr(rel, a.i[0]);
                if (relation_attr.flags & 2) != 0 {
                    let nv = pg_leaf::lookup_not_null(a.u[1], a.i[0])?;
                    ok = nv != 0;
                }
            }
            let il = if ok {
                let il_a = pg_leaf::relation_indexes(rel)?;
                il_a
            } else {
                ptr::null_mut()
            };
            (ok, il, u64::from(ok))
        };
        let _ = ok;
        *a = SiftPbLeafArgs::default().ptrs((rel, il)).with_u(&[am]);
    } else {
        if a.u[0] == 3 {
            let _ = pg_leaf::free_list(a.p[1])?;
        }
        pg_leaf::table_close(a.p[0], 1)?;
    }
    Ok(())
}
pub fn datum_op(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    match a.u[0] {
        0 => {
            let ap = pg_leaf::packed_bytes(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
            let ln = ap.len as u32;
            let dst = pg_leaf::alloc(u64::from(ln.max(1)))?;
            if ln > 0 {
                unsafe {
                    ptr::copy_nonoverlapping(ap.data.cast::<u8>(), dst.cast::<u8>(), ln as usize)
                };
            }
            a.p[0] = dst;
            a.u[0] = u64::from(ln);
        }
        1 | 4 => {
            let ap = pg_leaf::finite_double(u2p(fd_get(a.p[0], FD_CONST_CONSTVALUE)))?;
            *a = SiftPbLeafArgs::default()
                .with_u(&[ap.finite])
                .with_d(&[ap.value]);
        }
        3 => {
            let ap = pg_leaf::array_info(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
            a.u[0] = ap.count.max(0) as u64;
        }
        5 => {
            let ap = pg_leaf::text_cstring(fd_get(a.p[0], FD_CONST_CONSTVALUE))?;
            a.p[0] = ap;
        }
        6 => {
            let [cnl, cty] = fd_batch(a.p[0], [FD_CONST_CONSTISNULL, FD_CONST_CONSTTYPE]);
            read_fields!(
                a.p[1],
                onl = FD_CONST_CONSTISNULL,
                oty = FD_CONST_CONSTTYPE,
                ov = FD_CONST_CONSTVALUE
            );
            if cnl == 0 && onl == 0 && cty == 1186 && (oty == 1114 || oty == 1184) {
                let interval = inspect::interval(a.p[0]);
                *a = SiftPbLeafArgs::default().with_u(&[1]).with_i(&[
                    interval.month as i64,
                    interval.day as i64,
                    interval.time as i64,
                    ov as i64,
                ]);
            } else {
                *a = SiftPbLeafArgs::default();
            }
        }
        _ => {
            let is7 = a.u[0] == 7;
            let ac = if is7 { a.p[1] } else { a.p[0] };
            if read::const_isnull(ac as u64) != 0 {
                a.u[0] = 0;
                return Ok(());
            }
            let ap = pg_leaf::array_info(read::const_value(ac as u64))?;
            let (ar, et) = (ap.array, ap.element);
            if is7 {
                let lt = pg_leaf::expression_info(a.p[0])?;
                if et != lt.ty && !crate::plan::host::inlines::sift_int_pair(lt.ty, et) {
                    a.u[0] = 0;
                    return Ok(());
                }
            }
            if !matches!(et, 21 | 23 | 20 | 1082 | 1114 | 1184) {
                a.u[0] = 0;
                return Ok(());
            }
            let da = crate::plan::host::inlines::array_elements(ar, et)?;
            let n = da.count as usize;
            let mut on = if is7 { a.u[1] as usize } else { 0 };
            let buf = if is7 {
                ptr::null_mut()
            } else {
                pg_leaf::alloc((n.max(1) * 8) as u64)?
            };
            for i in 0..n {
                // SAFETY: `da.values`/`da.nulls` are `Datum[n]`/`bool[n]` from `deconstruct_array`.
                if unsafe { *da.nulls.cast::<bool>().add(i) } {
                    continue;
                }
                let raw = unsafe { *da.values.cast::<u64>().add(i) };
                let v: i64 = if et == 21 {
                    raw as i16 as i64
                } else if et == 23 || et == 1082 {
                    raw as i32 as i64
                } else {
                    raw as i64
                };
                if is7 {
                    if on >= crate::plan::consts::SIFT_FUSE_MAX_SPANS || v == i64::MAX {
                        a.u[0] = 0;
                        return Ok(());
                    }
                    unsafe {
                        *a.p[2].cast::<i64>().add(on) = v;
                        *a.p[3].cast::<i64>().add(on) = v + 1;
                    }
                } else {
                    unsafe { *buf.cast::<u64>().add(on) = v as u64 };
                }
                on += 1;
            }
            *a = SiftPbLeafArgs::default()
                .ptrs((buf,))
                .with_u(&[1, on as u64]);
        }
    }
    Ok(())
}
pub fn plan_run(a: &mut SiftPbLeafArgs) -> Result<(), SiftError> {
    let mut ap = SiftApArgs::default();
    if a.u[0] == 4 {
        let qts = u2p(invoke::call!(
            pg_analyze_and_rewrite_fixedparams,
            ptr_ptr_ptr_ptr_int_ptr,
            p2u(a.p[0]),
            p2u(a.p[1]),
            0,
            0,
            0
        )?);
        a.p[0] = u2p(invoke::call!(
            pg_plan_queries,
            hybrid_plan,
            p2u(qts),
            p2u(a.p[1]),
            2048,
            0
        )?);
    } else {
        ap.p = a.p;
        ap.i = a.i;
        let r = op_d(0, a.u[0], ap)?;
        a.p = r.p;
        a.i = r.i;
    }
    Ok(())
}
