#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;
use crate::plan::host::client::list_ptr;
use crate::plan::host::inlines::{copy_string, read_fields};
use crate::plan::host::inspect;
use crate::plan::host::invoke;
use crate::plan::host::operations;
use crate::plan::host::pg_leaf;

pub fn star_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        1 if fd_get(a.p[0], FD_PARAM_PARAMKIND) != 1 => {
            // PARAM_EXEC == 1, PARAM_EXTERN == 0
            let pk = fd_get(a.p[0], FD_PARAM_PARAMKIND);
            if pk != 0 || a.p[2].is_null() {
                a.u[0] = if pk == 0 && a.i[0] != 0 { 2 } else { 0 };
                return Ok(true);
            }
            let (mut ad, mut an) = (0u64, false);
            if invoke::call!(
                sift_agg_param_value,
                bool_ptr_ptr_ptr_ptr,
                p2u(a.p[2]),
                p2u(a.p[0]),
                p2u(&raw mut ad),
                p2u(&raw mut an)
            )? == 0
            {
                a.u[0] = 0;
            } else {
                *a = SiftApArgs::default().with_u(&[1, ad, u64::from(an)]);
            }
            Ok(true)
        }
        2 => {
            let mut ra = SiftApArgs::default();
            ra.u[0] = 2;
            ra.u[1] = a.u[1];
            operations::pg_star_plan(&mut ra)?;
            let [tfn_id, ffn, cfn, sfn, dfn, tty] =
                [ra.u[0], ra.u[1], ra.u[2], ra.u[3], ra.u[4], ra.u[5]];
            let ti = pg_leaf::type_layout(tty as u32)?;
            let (tl, bv) = (ti.len, ti.byval != 0);
            let is_vol = |oid: u64| -> Result<bool, SiftError> {
                Ok(oid != 0 && (invoke::call!(func_volatile, char_u32, oid)? as u8) == b'v')
            };
            let is_ps = |oid: u64| -> Result<bool, SiftError> {
                Ok(oid == 0 || (invoke::call!(func_parallel, char_u32, oid)? as u8) == b's')
            };
            let agg_oid = a.u[1];
            let vol = is_vol(tfn_id)? || is_vol(ffn)?;
            let par =
                is_ps(agg_oid)? && is_ps(tfn_id)? && is_ps(cfn)? && is_ps(sfn)? && is_ps(dfn)?;
            let pgcat = invoke::call!(get_func_namespace, u32_u32, agg_oid)? == 11;
            let osa = !a.p[0].is_null()
                && invoke::call!(sift_agg_osa_shippable, bool_ptr, p2u(a.p[0]))? != 0;
            a.u[0] = u64::from(vol)
                | (u64::from(cfn != 0) << 1)
                | (u64::from(is_polymorphic(tty as u32)) << 2)
                | (u64::from(is_vol(cfn)?) << 3)
                | (u64::from(tty == 2281) << 4)
                | (u64::from(sfn != 0 && dfn != 0) << 5)
                | (u64::from(par) << 6)
                | (u64::from(pgcat) << 7)
                | (u64::from(!bv && tl <= 0) << 8)
                | (u64::from(osa) << 9);
            a.p[0] = if pgcat {
                u2p(invoke::call!(get_func_name, ptr_u32, agg_oid)?)
            } else {
                ptr::null_mut()
            };
            Ok(true)
        }
        8 => {
            let rel = a.p[0];
            let [tbl, rid, ix, ops, np, ic] = fd_batch(rel, AGG_REL_FIELDS);
            let jb = fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB);
            let leaf: i64 = if jb == 0 {
                -1
            } else if a.u[1] != 0 {
                let ml = fd_get(u2p(jb), FD_SIFTJSONBOPS_MEMBER_LEAF);
                if ml != 0 {
                    invoke::int_u32_int_ptr(u2p(ml), rid, a.i[0] as u64, p2u(a.p[1]))? as i64
                } else {
                    -1
                }
            } else {
                let kl = fd_get(u2p(jb), FD_SIFTJSONBOPS_KEY_LEAF);
                let oid = if tbl != 0 {
                    rid
                } else {
                    fd_get(u2p(ix), FD_INDEXOPTINFO_INDEXOID)
                };
                invoke::int_u32_bool_int_ptr(
                    u2p(kl),
                    oid,
                    u64::from(tbl != 0),
                    a.i[0] as u64,
                    p2u(a.p[1]),
                )? as i64
            };
            let d = if leaf >= 0 {
                let lvs = u2p(invoke::call!(sift_agg_rel_leaves, ptr_ptr, p2u(rel))?);
                u2p(fd_get(lvs, FD_SIFTCOLSCHEMA_COLS) + (leaf as u64) * struct_size(SZ_SIFTCOLDEF))
            } else {
                ptr::null_mut()
            };
            let [ev, pc, ke, kp] = if jb != 0 {
                fd_batch(
                    u2p(jb),
                    [
                        FD_SIFTJSONBOPS_EXACT_VALUES,
                        FD_SIFTJSONBOPS_PATH_CASTS,
                        FD_SIFTJSONBOPS_KEY_EXISTS,
                        FD_SIFTJSONBOPS_KEY_PRESENCE,
                    ],
                )
            } else {
                [0; 4]
            };
            let (dpar, dkind, dstore, dtype, dflags, has_k) = if !d.is_null() {
                read_fields!(
                    d,
                    pa = FD_SIFTCOLDEF_PARENT,
                    k = FD_SIFTCOLDEF_KIND,
                    st = FD_SIFTCOLDEF_STORE,
                    ty = FD_SIFTCOLDEF_TYPE,
                    fl = FD_SIFTCOLDEF_FLAGS,
                    ln = FD_SIFTCOLDEF_LANE,
                    pth = FD_SIFTCOLDEF_PATH
                );
                let has_p = pth != 0 && unsafe { *(pth as usize as *const u8) } != 0;
                // SIFT_COLS_VAR == 5, SIFT_COLD_DERIVED == 0x60
                let hk = st != 5 && has_p && ln == 0 && (fl & 0x60) == 0;
                (pa as i16 as u16, k, st, ty, fl, hk)
            } else {
                ((-1i16) as u16, 0, 0, 0, 0, false)
            };
            let b = u64::from(tbl != 0)
                | (u64::from(jb != 0) << 1)
                | (u64::from(ev != 0) << 2)
                | (u64::from(pc != 0) << 3)
                | (u64::from(ke != 0) << 4)
                | (u64::from(kp != 0) << 5)
                | (u64::from(np != 0) << 6)
                | (u64::from(ic != 0) << 7)
                | (u64::from(has_k) << 8);
            let dpack = if !d.is_null() {
                (dkind & 0xFF)
                    | ((dstore & 0xFF) << 8)
                    | ((dtype & 0xFFFF) << 16)
                    | ((dflags & 0xFFFF_FFFF) << 32)
            } else {
                0
            };
            *a = SiftApArgs::default().with_u(&[
                (leaf as u32 as u64) | (u64::from(dpar) << 32),
                b,
                dpack,
            ]);
            Ok(true)
        }
        9 => {
            let q = a.p[0];
            let kind = int_val(q, 0);
            let att = int_val(q, 1);
            let ops = u2p(invoke::call!(
                sift_store_ops_require,
                ptr_u32_bool,
                a.u[1],
                u64::from(a.u[2] != 0)
            )?);
            let jb = u2p(fd_get(ops, FD_SIFTSTOREOPS_JSONB));
            let kl = u2p(fd_get(jb, FD_SIFTJSONBOPS_KEY_LEAF));
            let key = if kind == 3 {
                ptr::null_mut()
            } else {
                u2p(fd_get(u2p(list_ptr(q.cast(), 2)), FD_STRING_SVAL))
            };
            let leaf: i64 = if !key.is_null() {
                let dup = copy_string(key)?;
                let snode = pg_leaf::make_string(dup, 0)?;
                let l1 = pg_leaf::list1(snode)?;
                invoke::int_u32_bool_int_ptr(
                    kl,
                    a.u[1],
                    u64::from(a.u[2] != 0),
                    att as u64,
                    p2u(l1),
                )? as i64
            } else {
                int_val(q, 2)
            };
            let nk_ptr = a.p[2].cast::<c_int>();
            let idx = unsafe {
                let cur = *nk_ptr;
                *nk_ptr = cur + 1;
                cur as u64
            };
            let sk = u2p(p2u(a.p[1]) + idx * struct_size(SZ_SCANKEYDATA));
            unsafe { ptr::write_bytes(sk.cast::<u8>(), 0, struct_size(SZ_SCANKEYDATA) as usize) };
            let (strat, arg) = if key.is_null() {
                let st = int_val(q, 3) as u64;
                let nn = u64::from(int_val(q, 4) as u32);
                (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
            } else if kind == 1 {
                (30u64, cstr_to_text(key)?)
            } else {
                let mask = int_val(q, 3) as u32 as u64;
                (32u64, ((leaf as u64) << 16) | mask)
            };
            fd_set_batch(
                sk,
                [
                    (FD_SCANKEYDATA_SK_ATTNO, att as u64),
                    (FD_SCANKEYDATA_SK_STRATEGY, strat),
                    (FD_SCANKEYDATA_SK_ARGUMENT, arg),
                ],
            );
            Ok(true)
        }
        10 if a.i[0] == 6 || a.i[0] == 7 => {
            let idx = a.u[1] * crate::plan::abi::star::SIFT_STAR_MAX_PAY as u64 + a.u[2];
            let base = fd_addr(a.p[0], FD_AGGPLAN_DIM_PEXPR);
            if a.i[0] == 6 {
                a.p[0] = u2p(arr_rw(base, 8, idx, false, 0));
            } else {
                arr_rw(base, 8, idx, true, p2u(a.p[1]));
            }
            Ok(true)
        }
        10 if a.i[0] == 11 => {
            let mut col = [0u64; 16];
            invoke::call!(
                sift_agg_vec_type,
                bool_u32_i32_ptr,
                a.u[1],
                a.u[2],
                p2u(col.as_mut_ptr())
            )?;
            a.i[0] = fd_get(col.as_ptr().cast(), FD_SIFTAGGINCOL_SCALE) as i64;
            Ok(true)
        }
        11 if a.i[0] == 3 => {
            let cr = a.p[1];
            if a.i[1] == 3 {
                let opc = invoke::call!(GetDefaultOpClass, u32_u32_u32, 23, 403)?;
                let fam = invoke::call!(get_opclass_family, u32_u32, opc)?;
                let oa = pg_leaf::operator_strategy(a.u[1], fam)?;
                a.u[0] = oa;
                return Ok(true);
            }
            if cr.is_null() && a.i[1] == 0 {
                let natts = fd_get(a.p[0], FD_SIFTSTORESCHEMA_NATTS) as i64;
                let att = a.u[2] as i64;
                let af = fd_get(a.p[0], FD_SIFTSTORESCHEMA_ATT_FIRST);
                let in_st = att > 0
                    && att <= natts
                    && (arr_rw(u2p(af), 4, att as u64, false, 1) as i64) >= 0;
                let ex = in_st
                    && invoke::call!(
                        sift_store_table_col_exact,
                        bool_ptr_i16,
                        p2u(a.p[0]),
                        att as u64
                    )? != 0;
                a.u[0] = u64::from(in_st) | (u64::from(ex) << 1);
                return Ok(true);
            }
            let _ = (
                sift_col_rel as *const c_void,
                sift_col_numeric_key_fits as *const c_void,
                sift_store_ops_require as *const c_void,
            );
            Ok(false)
        }
        _ => Ok(false),
    }
}
pub fn plan_hooks(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        match (a.u[0], a.u[1]) {
            (1, 0) => {
                let (cc, ic) = (a.i[0] as usize, a.i[1]);
                let mut v = [0u64; 8];
                let mut n = [
                    false,
                    false,
                    a.p[3].is_null(),
                    a.p[4].is_null(),
                    !(cc > 4 && !a.p[5].is_null()),
                    true,
                    true,
                    true,
                ];
                v[0] = invoke::call!(cstring_to_text_with_len, ptr_ptr_int, p2u(a.p[2]), a.u[3])?;
                v[1] = u64::from(a.u[2] != 0);
                if !a.p[3].is_null() {
                    v[2] = cstr_to_text(a.p[3])?;
                }
                if !a.p[4].is_null() {
                    v[3] =
                        invoke::call!(cstring_to_text_with_len, ptr_ptr_int, p2u(a.p[4]), a.u[4])?;
                }
                if cc > 4 && !a.p[5].is_null() {
                    v[4] = cstr_to_text(a.p[5])?;
                }
                if a.d[0] > 0.0 && a.d[0].is_finite() {
                    v[cc] = a.d[0].to_bits();
                    n[cc] = false;
                }
                if a.d[1] >= 0.0 {
                    v[cc + 1] = a.d[1].to_bits();
                    n[cc + 1] = false;
                }
                if ic >= 0 && !a.p[6].is_null() {
                    v[ic as usize] = cstr_to_text(a.p[6])?;
                    n[ic as usize] = false;
                }
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 3) => {
                let rsi = u2p(fd_get(a.p[0], FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO));
                invoke::call!(InitMaterializedSRF, void_ptr_u32, p2u(a.p[0]), 0)?;
                let [sr, sd] =
                    fd_batch(rsi, [FD_RETURNSETINFO_SETRESULT, FD_RETURNSETINFO_SETDESC]);
                let tys: [u32; 4] = [25, 25, 25, 25];
                invoke::call!(
                    sift_api_check_desc,
                    void_ptr_ptr_int_int,
                    sd,
                    p2u(tys.as_ptr()),
                    3,
                    4
                )?;
                a.p[0] = u2p(sr);
                a.p[1] = u2p(sd);
                Ok(true)
            }
            (1, 4) => {
                let cat = if a.u[2] != 0 {
                    c"limit".as_ptr()
                } else {
                    c"semantic".as_ptr()
                };
                let v = [
                    cstr_to_text(a.p[2])?,
                    cstr_to_text(cat.cast_mut().cast())?,
                    cstr_to_text(a.p[3])?,
                    cstr_to_text(a.p[4])?,
                ];
                let n = [false; 4];
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 8) => {
                let r = pg_leaf::context_zero(a.p[0], 16)?;
                let own = u2p(invoke::call!(
                    sift_rs_own,
                    ptr_ptr_ptr_ptr,
                    p2u(a.p[0]),
                    p2u(a.p[1]),
                    p2u(a.p[2])
                )?);
                // SiftFilterReg layout: { SiftRsOwned *own; SiftRsFilterReg *rs; }

                *r.cast::<*mut c_void>() = own;
                *r.cast::<*mut c_void>().add(1) = a.p[1];

                a.p[0] = r;
                Ok(true)
            }
            (2, 8) => {
                a.u[0] = u64::from(memo_publish(a.p[0], a.p[1])?);
                Ok(true)
            }
            (2, 2) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 99;
                operations::pg_plan_hooks(&mut ra)?;
                let slots = ra.p[0].cast::<SpecsMemoSlot>();
                let target = CStr::from_ptr(a.p[0].cast()).to_bytes();
                for i in 0..8 {
                    let s = &mut *slots.add(i);
                    if !s.cx.is_null()
                        && s.index == a.u[2] as u32
                        && CStr::from_ptr(s.text.cast()).to_bytes() == target
                    {
                        s.used = invoke::call!(sift_cache_tick, u64)?;
                        a.p[0] = s.specs;
                        return Ok(true);
                    }
                }
                a.p[0] = ptr::null_mut();
                Ok(true)
            }
            (2, 3) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 98;
                operations::pg_plan_hooks(&mut ra)?;
                let g0 = crate::plan::host::snapshot::planner_settings();
                a.p[0] = u2p(invoke::call!(
                    sift_cache_create_context_in,
                    ptr_ptr_ptr,
                    p2u(g0.current_context),
                    p2u(c"sift cache scope specs".as_ptr())
                )?);
                Ok(true)
            }
            (2, 4) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 97;
                operations::pg_plan_hooks(&mut ra)?;
                let slot = ra.u[0] as usize;
                let s = &mut *ra.p[0].cast::<SpecsMemoSlot>().add(slot);
                if memo_publish(core::ptr::from_mut(s).cast(), a.p[0])? {
                    s.index = a.u[2] as u32;
                    s.text = a.p[1];
                    s.specs = a.p[2];
                } else {
                    s.index = 0;
                    s.text = ptr::null_mut();
                    s.specs = ptr::null_mut();
                }
                a.u[0] = slot as u64;
                Ok(true)
            }
            (2, 5) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 96;
                operations::pg_plan_hooks(&mut ra)?;
                let g = ra.u[0];
                let slots = ra.p[0].cast::<LegsMemoSlot>();
                for i in 0..4 {
                    let s = &mut *slots.add(i);
                    if !s.cx.is_null()
                        && s.gen_id == g
                        && s.index == a.u[2] as u32
                        && s.scope == a.i[0] as c_int
                    {
                        s.used = invoke::call!(sift_cache_tick, u64)?;

                        ptr::copy_nonoverlapping(s.legs.as_ptr(), a.p[0].cast::<SiftScopeLeg>(), 2);
                        *a = SiftApArgs::default()
                            .with_u(&[1, g])
                            .with_i(&[i64::from(s.n)]);
                        return Ok(true);
                    }
                }
                *a = SiftApArgs::default().with_u(&[0, g]);
                Ok(true)
            }
            (2, 6) => {
                ptr::write_bytes(
                    a.p[1].cast::<u8>(),
                    0,
                    2 * core::mem::size_of::<SiftScopeLeg>(),
                );
                let n = invoke::call!(
                    sift_scope_legs_find,
                    int_ptr_int_ptr,
                    p2u(a.p[0]),
                    a.i[0] as u64,
                    p2u(a.p[1])
                )? as i64;
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 95;
                ra.u[2] = a.u[2];
                operations::pg_plan_hooks(&mut ra)?;
                *a = SiftApArgs::default().with_u(&[ra.u[0]]).with_i(&[n]);
                Ok(true)
            }
            (2, 7) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 94;
                operations::pg_plan_hooks(&mut ra)?;
                let slot = ra.u[0] as usize;
                let s = &mut *ra.p[0].cast::<LegsMemoSlot>().add(slot);
                let g0 = crate::plan::host::snapshot::planner_settings();
                let cx = u2p(invoke::call!(
                    sift_cache_create_context_in,
                    ptr_ptr_ptr,
                    p2u(g0.current_context),
                    p2u(c"sift cache scope legs".as_ptr())
                )?);
                let old = pg_leaf::switch(cx);
                let mut cp = [
                    *a.p[0].cast::<SiftScopeLeg>(),
                    *a.p[0].cast::<SiftScopeLeg>().add(1),
                ];
                for leg in cp.iter_mut().take(a.i[1] as usize) {
                    leg.pred = pg_leaf::ast_copy(leg.pred)?;
                    leg.via_pred = pg_leaf::ast_copy(leg.via_pred)?;
                }
                let _ = pg_leaf::switch(old);
                if memo_publish(core::ptr::from_mut(s).cast(), cx)? {
                    s.index = a.u[2] as u32;
                    s.scope = a.i[0] as c_int;
                    s.gen_id = a.u[3];
                    s.n = a.i[1] as c_int;
                    s.legs = cp;
                } else {
                    ptr::write_bytes(s.legs.as_mut_ptr(), 0, 2);
                    s.index = 0;
                    s.n = 0;
                }
                Ok(true)
            }
            (3, 4) => {
                let ctes = fd_get(u2p(fd_get(a.p[2], FD_CTEWALK_MEMO)), FD_SCANMEMO_CTES);
                let k = CteKey {
                    owner: a.p[0],
                    cte: a.p[1],
                };
                a.u[0] = u64::from(
                    invoke::call!(
                        hash_search,
                        ptr_ptr_ptr_int_ptr,
                        ctes,
                        p2u(&raw const k),
                        0,
                        0
                    )? != 0,
                );
                Ok(true)
            }
            (4, 2) => {
                let q = a.p[0];
                let (np, nv) = (a.u[2] as usize, a.u[3] as usize);

                ptr::write_bytes(q.cast::<u8>(), 0, struct_size(SZ_SIFTAGGCARDQUERY) as usize);
                let preds = fd_addr(q, FD_SIFTAGGCARDQUERY_PREDS);
                let eq = fd_addr(q, FD_SIFTAGGCARDQUERY_EQ);
                let vals = if nv > 0 {
                    let b = pg_leaf::alloc((nv * 8) as u64)?;
                    ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), b.cast::<u8>(), nv * 8);
                    b
                } else {
                    ptr::null_mut()
                };
                fd_set_batch(
                    q,
                    [
                        (FD_SIFTAGGCARDQUERY_Q_PREDS, p2u(preds)),
                        (FD_SIFTAGGCARDQUERY_Q_NPREDS, np as u64),
                        (FD_SIFTAGGCARDQUERY_Q_LEAD_COL, (-1i64) as u64),
                        (
                            FD_SIFTAGGCARDQUERY_Q_HAS_UNCOVERED,
                            u64::from(!a.p[3].is_null()),
                        ),
                    ],
                );
                fd_set_batch(
                    q,
                    [
                        (FD_SIFTAGGCARDQUERY_REST, p2u(a.p[3])),
                        (FD_SIFTAGGCARDQUERY_VALS, p2u(vals)),
                        (FD_SIFTAGGCARDQUERY_NVALS, nv as u64),
                        (FD_SIFTAGGCARDQUERY_CAP, nv as u64),
                    ],
                );
                let psz = struct_size(SZ_SIFTCARDPRED) as usize;
                let offs = a.p[5].cast::<[usize; 2]>();
                for i in 0..np {
                    let dst = preds.cast::<u8>().add(i * psz);
                    let src = a.p[1].cast::<u8>().add(i * psz);
                    ptr::copy_nonoverlapping(src, dst, psz);
                    let eq_i = *a.p[4].cast::<u64>().add(i);
                    arr_rw(eq, 8, i as u64, true, eq_i);
                    let [off, cnt] = *offs.add(i);
                    if cnt > 0 {
                        fd_set_batch(
                            dst.cast(),
                            [
                                (FD_SIFTCARDPRED_VALS, p2u(vals) + (off * 8) as u64),
                                (FD_SIFTCARDPRED_NVALS, cnt as u64),
                                (FD_SIFTCARDPRED_NVALS, cnt as u64),
                                (FD_SIFTCARDPRED_NVALS, cnt as u64),
                            ],
                        );
                    }
                }
                Ok(true)
            }
            (4, 3) => {
                let g3 = crate::plan::host::snapshot::planner_constants();
                let dsz = ((g3.store_sizes >> 32) & 0xFFFF) as usize;
                let deriv = fd_addr(a.p[1], FD_SIFTAGGSPEC_DERIVE)
                    .cast::<u8>()
                    .add(a.i[0] as usize * dsz);
                let mut item = [0u64; 1024];
                invoke::call!(
                    sift_agg_pgexpr_item,
                    void_ptr_ptr_ptr,
                    p2u(a.p[1]),
                    p2u(deriv),
                    p2u(item.as_mut_ptr())
                )?;
                let hdr = &*item.as_ptr().cast::<SiftAggPgItemHdr>();
                let qc = pg_leaf::qual_cost(hdr.expr, a.p[0], 0)?;
                let mut rd = a.p[2];
                let fliha = i64::from(crate::plan::consts::FIRST_LOW_INVALID_HEAP_ATT);
                let col_sz = struct_size(SZ_SIFTAGGCOL) as usize;
                let cols_base = item
                    .as_ptr()
                    .cast::<u8>()
                    .add(core::mem::size_of::<SiftAggPgItemHdr>());
                for j in 0..hdr.nin as usize {
                    let c = cols_base.add(j * col_sz).cast::<c_void>();
                    let [src, att] = fd_batch(c, [FD_SIFTAGGCOL_SRC, FD_SIFTAGGCOL_ATTNO]);
                    if src == 0 && (att as i64) > 0 {
                        rd = pg_leaf::bms_add_member(rd, (att as i64) - fliha)?;
                    }
                }
                let g0 = crate::plan::host::snapshot::planner_settings();
                *a = SiftApArgs::default()
                    .ptrs((rd,))
                    .with_d(&[qc.per_tuple + f64::from(hdr.nin) * g0.operator_cost]);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

/// `intVal` of the `i`th `Integer` node of a jsonb key qual.
fn int_val(q: *mut c_void, i: i64) -> i64 {
    inspect::integer_value(u2p(list_ptr(q.cast(), i))) as i64
}

fn put_values(a: &SiftApArgs, v: &[u64], n: &[bool]) -> Result<(), SiftError> {
    invoke::call!(
        tuplestore_putvalues,
        void_ptr_ptr_ptr_ptr,
        p2u(a.p[0]),
        p2u(a.p[1]),
        p2u(v.as_ptr()),
        p2u(n.as_ptr())
    )?;
    Ok(())
}

const AGG_REL_FIELDS: [u16; 6] = [
    FD_SIFTAGGREL_TABLE,
    FD_SIFTAGGREL_RELOID,
    FD_SIFTAGGREL_INDEX,
    FD_SIFTAGGREL_OPS,
    FD_SIFTAGGREL_NUMERIC_PATHS,
    FD_SIFTAGGREL_INT_CASTS,
];
