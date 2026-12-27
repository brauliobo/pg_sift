//! Rust implementation of `source_rel` and `unique_key` migrated from
//! `src/host_pg/agg_exec_inset_keys.c`.

use super::native;
use crate::abi::consts::{ACCESS_SHARE_LOCK, INDEX_MAX_KEYS};
use crate::ile::leaf;
use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::BTEQUAL_STRATEGY_NUMBER;
use sift_host::SiftError;

use crate::guard::opt_slice;
use crate::hooks::pg_op;
use crate::ile_pg_entry;

use crate::ile::pg::TAG_CONST;
use crate::ile::pg::TAG_PARAM;
use crate::ile::pg::TAG_SCALAR_ARRAY_OP;
use crate::ile::pg::TAG_VAR;
use crate::ile::pg::expr_type;
use crate::ile::pg::index_opt_keys;
use crate::ile::pg::list_len;
use crate::ile::pg::list_nth;
use crate::ile::pg::node_tag;
use crate::ile::pg::nodes_equal;
use crate::ile::pg::opexpr_binary;
use crate::ile::pg::pg_free;
use crate::ile::pg::ptr_u64;
use crate::ile::pg::u64_ptr;

use crate::plan::consts::SIFT_AGG_UNIQUE_KEYS;

use super::keys_src::*;
use crate::abi::consts::{
    PARAM_EXTERN, RELKIND_MATVIEW, RELKIND_RELATION, RTE_RELATION, RTE_RESULT,
};
/* ---- 2. unique_key ---- */

pub fn att_not_null_impl(relid: u32, att: c_int) -> Result<bool, SiftError> {
    native::notnull_bool(u64::from(relid), att as i64 as u64)
}

pub unsafe extern "C" fn sift_agg_att_not_null(relid: u32, att: c_int) -> bool {
    ile_pg_entry!(false, { att_not_null_impl(relid, att) })
}

pub unsafe extern "C" fn sift_agg_var_nonnull(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const c_void,
    v: *const c_void,
) -> bool {
    ile_pg_entry!(false, {
        if v.is_null() {
            return Ok(false);
        }
        let vv = pg_op(10, ptr_u64(v), 0, 0)?;
        let vno = (vv & 0xffff) as u32;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let nul_empty = (vv >> 48) != 0;
        if vlup != 0 || vatt <= 0 || !nul_empty {
            return Ok(false);
        }
        let rte = native::rte_ptr(root as *mut _, u64::from(vno))?;
        let rfl = pg_op(22, ptr_u64(rte), 0, 1)?;
        let relid = pg_op(22, ptr_u64(rte), 0, 2)? as u32;
        if (rfl & 0xff) as u32 == RTE_RELATION
            && ((rfl >> 16) & 1) == 0
            && matches!(
                ((rfl >> 8) & 0xff) as u32,
                RELKIND_RELATION | RELKIND_MATVIEW
            )
            && att_not_null_impl(relid, c_int::from(vatt))?
            && native::relation_bool(11, u64::from(relid), i64::from(vatt) as u64)?
        {
            return Ok(true);
        }
        if !rel.is_null() {
            let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
            for i in 0..list_len(br)? {
                let cl = native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0];
                let nnv = native::scan_cost_ptr(9, cl, 0, 0, 0, 0, 0)?;
                if native::change_bool(ptr_u64(nnv), 6, ptr_u64(v), 0)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

fn ukey_is(
    key: &CSiftAggKey,
    varno: u32,
    attno: i16,
    expr: *const c_void,
    opf: u32,
    coll: u32,
) -> Result<bool, SiftError> {
    let e = u64_ptr::<c_void>(pg_op(5, ptr_u64(key.expr), 0, 0)?);
    if e.is_null() {
        return Ok(false);
    }
    let matched = if attno != 0 {
        if node_tag(e)? != TAG_VAR {
            false
        } else {
            let vv = pg_op(10, ptr_u64(e), 0, 0)?;
            (vv & 0xffff) as u32 == varno && ((vv >> 16) & 0xffff) as i16 == attno
        }
    } else {
        let pe = u64_ptr::<c_void>(pg_op(5, ptr_u64(expr), 0, 0)?);
        node_tag(e)? != TAG_VAR && nodes_equal(e, pe)?
    };
    if !matched {
        return Ok(false);
    }
    Ok(key.opno != 0
        && pg_op(25, u64::from(key.opno), u64::from(opf), 14)? as i32 == BTEQUAL_STRATEGY_NUMBER
        && (coll == 0 || key.collid == coll || pg_op(25, u64::from(key.collid), 0, 15)? != 0))
}

pub fn unique_index_on(
    relid: u32,
    varno: u32,
    nkey: usize,
    nord: usize,
    keys: &[CSiftAggKey],
    quals: *const sift_abi::PgList,
    max_keys: i32,
) -> Result<bool, SiftError> {
    let rel = native::close_ptr(0, u64::from(relid), ACCESS_SHARE_LOCK as u64)?;
    let ixs = native::relation_ptr(2, ptr_u64(rel), 0)?;
    let mut found = false;
    for i in 0..list_len(ixs)? {
        let ioid = crate::plan::host::client::list_oid(ixs.cast(), i as i64);
        let idx = native::close_ptr(2, ioid, ACCESS_SHARE_LOCK as u64)?;
        let im = native::relation_raw(15, ptr_u64(idx), 0)?;
        let fl = im[0];
        let nkeyatts = im[1] as i32;
        let pred = native::relation_ptr(3, ptr_u64(idx), 0)?;
        if !pred.is_null() {
            leaf::change_vars(pred, 1, u64::from(varno))?;
        }
        let usable = (fl & 1) != 0
            && (fl & 2) != 0
            && (fl & 4) != 0
            && (fl & 8) != 0
            && nkeyatts > 0
            && nkeyatts <= max_keys
            && (fl & 32) != 0
            && (pred.is_null()
                || native::scan_cost_bool(8, ptr_u64(pred), ptr_u64(quals), 0, 0, 0, 0)?);
        if usable {
            let exprs = native::relation_ptr(4, ptr_u64(idx), 0)?;
            if !exprs.is_null() {
                leaf::change_vars(exprs, 1, u64::from(varno))?;
            }
            let nulls_not_dist = (fl & 16) != 0;
            let indrelid = im[7] as u32;
            // SAFETY: `indkey`, `rd_opfamily`, `rd_indcollation` hold `nkeyatts` entries.
            let (ik, opfs, colls) = unsafe {
                let n = nkeyatts as usize;
                (
                    opt_slice(u64_ptr::<i16>(im[4]), n),
                    opt_slice(u64_ptr::<u32>(im[5]), n),
                    opt_slice(u64_ptr::<u32>(im[6]), n),
                )
            };
            let mut ec_idx = 0i32;
            let mut ok = true;
            for n in 0..(nkeyatts as usize) {
                let attno = ik[n];
                let e = if attno == 0 {
                    list_nth(exprs, ec_idx)?
                } else {
                    ptr::null_mut()
                };
                let mut k = 0usize;
                let lim = (nkey + nord).min(keys.len());
                while k < lim && !ukey_is(&keys[k], varno, attno, e, opfs[n], colls[n])? {
                    k += 1;
                }
                if k == lim
                    || ((k >= nkey || keys[k].null_safe)
                        && (attno == 0
                            || (!nulls_not_dist
                                && !att_not_null_impl(indrelid, c_int::from(attno))?)))
                {
                    ok = false;
                    break;
                }
                if attno == 0 {
                    ec_idx += 1;
                }
            }
            found = ok;
        }
        leaf::close_index(idx, ACCESS_SHARE_LOCK as u64)?;
        if found {
            break;
        }
    }
    crate::plan::host::pg::free_list(ixs)?;
    leaf::close_table(rel, ACCESS_SHARE_LOCK as u64)?;
    Ok(found)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unique_key(
    relid: u32,
    varno: u32,
    nkey: c_int,
    nord: c_int,
    keys: *const CSiftAggKey,
) -> bool {
    ile_pg_entry!(false, {
        let tot = (nkey.max(0) + nord.max(0)) as usize;
        // SAFETY: `keys` holds `nkey + nord` entries.
        let ks = unsafe { opt_slice(keys, tot) };
        unique_index_on(
            relid,
            varno,
            nkey.max(0) as usize,
            nord.max(0) as usize,
            ks,
            ptr::null(),
            INDEX_MAX_KEYS as i32,
        )
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_unique_column(relid: u32, attno: i16, opno: u32) -> bool {
    ile_pg_entry!(false, {
        let v = native::var_ptr(1, i64::from(attno) as u64, 0, -1i32 as i64 as u64, 0, 0)?;
        let k = [CSiftAggKey {
            expr: v,
            opno,
            collid: 0,
            null_safe: true,
        }];
        unique_index_on(relid, 1, 1, 0, &k, ptr::null(), 1)
    })
}

pub unsafe extern "C" fn sift_agg_unique_key_under(
    relid: u32,
    varno: u32,
    nkey: c_int,
    keys: *const CSiftAggKey,
    quals: *const sift_abi::PgList,
) -> bool {
    ile_pg_entry!(false, {
        let nk = (nkey.max(0) as usize).min(SIFT_AGG_UNIQUE_KEYS);
        // SAFETY: `keys` holds `nk` entries.
        let mut all = unsafe { opt_slice(keys, nk) }.to_vec();
        for i in 0..list_len(quals.cast())? {
            let op = list_nth(quals.cast(), i)?;
            let Some((a0, a1, mut opno, ic)) = opexpr_binary(op)? else {
                continue;
            };
            let mut e = u64_ptr::<c_void>(pg_op(5, ptr_u64(a0), 0, 0)?);
            let mut c = u64_ptr::<c_void>(pg_op(5, ptr_u64(a1), 0, 0)?);
            if !e.is_null() && node_tag(e)? == TAG_CONST {
                core::mem::swap(&mut e, &mut c);
                opno = pg_op(25, u64::from(opno), 0, 12)? as u32;
            }
            if all.len() < SIFT_AGG_UNIQUE_KEYS
                && !c.is_null()
                && node_tag(c)? == TAG_CONST
                && (pg_op(11, ptr_u64(c), 0, 0)? >> 32) == 0
                && opno != 0
                && !e.is_null()
                && node_tag(e)? != TAG_CONST
                && pg_op(8, ptr_u64(e), 0, 0)? == 0
            {
                all.push(CSiftAggKey {
                    expr: e,
                    opno,
                    collid: ic,
                    null_safe: false,
                });
            }
        }
        unique_index_on(
            relid,
            varno,
            all.len(),
            0,
            &all,
            quals,
            INDEX_MAX_KEYS as i32,
        )
    })
}

pub fn rel_unique_on_impl(rel: *const c_void, keys: &[CSiftAggKey]) -> Result<bool, SiftError> {
    let rw = native::rel_info_raw(rel as *mut _)?;
    let relid = rw[0] as u32;
    let br = u64_ptr::<c_void>(rw[6]);
    let clauses = native::clauses_ptr(br as *mut _)?;
    let mut pinned: Vec<(i16, u32, u32)> = Vec::new();
    for i in 0..list_len(br)? {
        let cl =
            u64_ptr::<c_void>(native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0]);
        let Some((a0, a1, mut opno, ic)) = opexpr_binary(cl)? else {
            continue;
        };
        let mut v = native::plain_var_ptr(a0 as *mut _)?;
        let mut val = a1;
        if v.is_null() {
            v = native::plain_var_ptr(a1 as *mut _)?;
            val = a0;
            opno = pg_op(25, u64::from(opno), 0, 12)? as u32;
        }
        if !v.is_null() && opno != 0 {
            let vv = pg_op(10, ptr_u64(v), 0, 0)?;
            let vno = (vv & 0xffff) as u32;
            let vatt = ((vv >> 16) & 0xffff) as i16;
            let val_ok = match node_tag(val)? {
                TAG_CONST => (pg_op(11, ptr_u64(val), 0, 0)? >> 32) == 0,
                TAG_PARAM => (pg_op(19, ptr_u64(val), 0, 0)? & 0xff) as u32 == PARAM_EXTERN,
                _ => false,
            };
            if vno == relid && vatt > 0 && val_ok {
                pinned.push((vatt, opno, ic));
            }
        }
    }
    let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
    let nn_atts = native::join_path_raw(0, ptr_u64(rel), 0, 0, 0, 0, 0, 0, 0)?[1];
    for i in 0..list_len(ixs)? {
        let ix = list_nth(ixs, i)?;
        let iw = native::join_path_raw(1, ptr_u64(ix), 0, 0, 0, 0, 0, 0, 0)?;
        let fl = iw[0];
        let nk = iw[1] as usize;
        let pred = u64_ptr::<c_void>(iw[2]);
        let exprs = u64_ptr::<c_void>(iw[3]);
        if (fl & 1) == 0 || (fl & 2) == 0 || (fl & 4) != 0 || nk == 0 {
            continue;
        }
        if !pred.is_null()
            && !native::scan_cost_bool(8, ptr_u64(pred), ptr_u64(clauses), 0, 0, 0, 0)?
        {
            continue;
        }
        let nnd = (fl & 8) != 0;
        let ix_rel_id = native::rel_info_raw((iw[6]) as *mut _)?[0] as u32;
        // SAFETY: `opfamily`, `indexcollations`, `indexkeys` (`int *`) hold `nk` entries.
        let (opfs, colls, iks) = unsafe {
            (
                opt_slice(u64_ptr::<u32>(iw[4]), nk),
                opt_slice(u64_ptr::<u32>(iw[5]), nk),
                index_opt_keys(iw[7], nk),
            )
        };
        let mut ec_idx = 0i32;
        let mut all_ok = true;
        for k in 0..nk {
            let att = iks[k] as i16;
            let e = if att == 0 {
                list_nth(exprs, ec_idx)?
            } else {
                ptr::null_mut()
            };
            let mut ok = false;
            for key in keys {
                if ukey_is(key, ix_rel_id, att, e, opfs[k], colls[k])?
                    && (!key.null_safe
                        || nnd
                        || (att > 0 && native::bitmap_bool(nn_atts, 1, i64::from(att) as u64)?))
                {
                    ok = true;
                    break;
                }
            }
            if !ok && e.is_null() {
                for &(patt, pop, pcoll) in &pinned {
                    if patt == att
                        && pg_op(25, u64::from(pop), u64::from(opfs[k]), 14)? as i32
                            == BTEQUAL_STRATEGY_NUMBER
                        && (pcoll == 0
                            || pcoll == colls[k]
                            || pg_op(25, u64::from(pcoll), 0, 15)? != 0)
                    {
                        ok = true;
                        break;
                    }
                }
            }
            if !ok {
                all_ok = false;
                break;
            }
            if !e.is_null() {
                ec_idx += 1;
            }
        }
        if all_ok {
            return Ok(true);
        }
    }
    Ok(false)
}

pub unsafe extern "C" fn sift_agg_rel_unique_on(
    rel: *const c_void,
    n: c_int,
    keys: *const CSiftAggKey,
) -> bool {
    ile_pg_entry!(false, {
        // SAFETY: `keys` holds `n` entries.
        let ks = unsafe { opt_slice(keys, n.max(0) as usize) };
        rel_unique_on_impl(rel, ks)
    })
}

pub fn query_one_row_at_most_impl(q: *const c_void) -> Result<bool, SiftError> {
    let fl = pg_op(21, ptr_u64(q), 0, 9)?;
    if ((fl >> 9) & 1) != 0
        || ((fl >> 7) & 1) != 0
        || ((fl >> 10) & 1) != 0
        || ((fl >> 2) & 1) != 0
        || ((fl >> 13) & 1) != 0
    {
        return Ok(false);
    }
    let rt = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 0)?);
    if list_len(rt)? == 1 {
        let r0 = list_nth(rt, 0)?;
        if (pg_op(22, ptr_u64(r0), 0, 1)? & 0xff) as u32 == RTE_RESULT {
            return Ok(true);
        }
    }
    if ((fl >> 3) & 1) != 0 {
        return Ok(pg_op(21, ptr_u64(q), 0, 7)? == 0);
    }
    let quals = u64_ptr::<c_void>(pg_op(21, ptr_u64(q), 0, 3)?);
    if pg_op(21, ptr_u64(q), 0, 7)? != 0
        || pg_op(21, ptr_u64(q), 0, 5)? != 0
        || ((fl >> 1) & 1) == 0
        || list_len(rt)? != 1
        || quals.is_null()
    {
        return Ok(false);
    }
    let t = list_nth(rt, 0)?;
    let rfl = pg_op(22, ptr_u64(t), 0, 1)?;
    if (rfl & 0xff) as u32 != RTE_RELATION || ((rfl >> 8) & 0xff) as u32 != RELKIND_RELATION {
        return Ok(false);
    }
    let relid = pg_op(22, ptr_u64(t), 0, 2)? as u32;
    let qlist = if node_tag(quals)? == crate::ile::pg::TAG_LIST {
        quals
    } else {
        u64_ptr::<c_void>(pg_op(7, ptr_u64(quals), 0, 0)?)
    };
    let mut keys: Vec<CSiftAggKey> = Vec::new();
    for i in 0..list_len(qlist)? {
        let cl = list_nth(qlist, i)?;
        let Some((a0, a1, _, _)) = opexpr_binary(cl)? else {
            continue;
        };
        let mut l = u64_ptr::<c_void>(pg_op(5, ptr_u64(a0), 0, 0)?);
        let mut r = u64_ptr::<c_void>(pg_op(5, ptr_u64(a1), 0, 0)?);
        if node_tag(r)? == TAG_VAR {
            core::mem::swap(&mut l, &mut r);
        }
        if node_tag(l)? != TAG_VAR || node_tag(r)? != TAG_CONST || keys.len() >= 64 {
            continue;
        }
        let vv = pg_op(10, ptr_u64(l), 0, 0)?;
        let vatt = ((vv >> 16) & 0xffff) as i16;
        let vlup = ((vv >> 32) & 0xffff) as u32;
        let vt = pg_op(10, ptr_u64(l), 0, 1)? as u32;
        let opno = pg_op(12, ptr_u64(cl), 0, 0)? as u32;
        let eq_opr = native::type_cache_raw(u64::from(vt))?[5] as u32;
        if vlup != 0
            || vatt < 1
            || (pg_op(11, ptr_u64(r), 0, 0)? >> 32) != 0
            || eq_opr != opno
            || expr_type(r)? != vt
        {
            continue;
        }
        let ic = pg_op(12, ptr_u64(cl), 0, 2)? as u32;
        keys.push(CSiftAggKey {
            expr: l,
            opno,
            collid: ic,
            null_safe: false,
        });
    }
    Ok(!keys.is_empty()
        && unique_index_on(
            relid,
            1,
            keys.len(),
            0,
            &keys,
            ptr::null(),
            INDEX_MAX_KEYS as i32,
        )?)
}

pub unsafe fn sift_agg_query_one_row_at_most(q: *const c_void) -> bool {
    ile_pg_entry!(false, { query_one_row_at_most_impl(q) })
}

pub unsafe extern "C" fn sift_agg_rel_unique_in_bound(
    rel: *const c_void,
    max_rows: *mut u32,
) -> bool {
    ile_pg_entry!(false, {
        let br = u64_ptr::<c_void>(native::rel_info_raw(rel as *mut _)?[6]);
        let ixs = u64_ptr::<c_void>(native::rel_paths_raw(rel as *mut _)?[0]);
        if br.is_null() || ixs.is_null() {
            return Ok(false);
        }
        let mut ustate = 0i32;
        let mut found = false;
        let mut best = u32::MAX;
        for i in 0..list_len(br)? {
            let cl = u64_ptr::<c_void>(
                native::restriction_raw((ptr_u64(list_nth(br, i)?)) as *mut _)?[0],
            );
            if node_tag(cl)? != TAG_SCALAR_ARRAY_OP {
                continue;
            }
            let s0 = pg_op(27, ptr_u64(cl), 0, 0)?;
            let args = u64_ptr::<c_void>(pg_op(27, ptr_u64(cl), 0, 1)?);
            if (s0 >> 32) == 0 || list_len(args)? != 2 || node_tag(list_nth(args, 1)?)? != TAG_CONST
            {
                continue;
            }
            if ustate == 0 {
                ustate = -1;
                for j in 0..list_len(ixs)? {
                    let iw =
                        native::join_path_raw(1, ptr_u64(list_nth(ixs, j)?), 0, 0, 0, 0, 0, 0, 0)?;
                    if (iw[0] & 1) != 0 && (iw[0] & 2) != 0 && (iw[0] & 4) == 0 && iw[1] > 0 {
                        ustate = 1;
                        break;
                    }
                }
                if ustate < 0 {
                    return Ok(false);
                }
            }
            let key = [CSiftAggKey {
                expr: list_nth(args, 0)?,
                opno: s0 as u32,
                collid: pg_op(27, ptr_u64(cl), 0, 2)? as u32,
                null_safe: false,
            }];
            if !rel_unique_on_impl(rel, &key)? {
                continue;
            }
            if max_rows.is_null() {
                return Ok(true);
            }
            let c = list_nth(args, 1)?;
            let n = if (pg_op(11, ptr_u64(c), 0, 0)? >> 32) == 0 {
                let raw = leaf::constant_value(ptr_u64(c))?;
                let aw = native::array_raw(raw)?;
                let cnt = leaf::array_length(aw[0])? as u32;
                if aw[1] != 0 {
                    pg_free(u64_ptr(aw[0]))?;
                }
                cnt
            } else {
                0
            };
            best = best.min(n);
            found = true;
        }
        if found {
            // SAFETY: `max_rows` checked non-null above.
            unsafe { *max_rows = best };
        }
        Ok(found)
    })
}
