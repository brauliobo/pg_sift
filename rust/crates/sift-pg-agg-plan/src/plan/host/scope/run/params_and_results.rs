use crate::plan::abi::star;
use crate::plan::consts;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::copy_string;
use crate::plan::host::scope::run::*;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::ffi::c_void;
use core::mem;
use sift_pg_base::pg::pg_try_call;
pub fn star_plan(a: &mut crate::plan::host::operations::ApStarPlan) -> Result<bool, SiftError> {
    match a.action {
        1 if fd_get(a.plan.cast_const().cast(), FD_PARAM_PARAMKIND) != 1 => {
            let pk = fd_get(a.plan.cast_const().cast(), FD_PARAM_PARAMKIND);
            if pk != 0 || a.expression.is_null() {
                a.action = if pk == 0 && a.kind != 0 { 2 } else { 0 };
                return Ok(true);
            }
            let (mut ad, mut an) = (0u64, false);
            if unsafe {
                pg_try_call(|| {
                    u64::from(sift_agg_param_value(
                        a.expression.cast(),
                        a.plan.cast(),
                        (&raw mut ad).cast(),
                        (&raw mut an).cast(),
                    ))
                })
            }? == 0
            {
                a.action = 0;
            } else {
                *a = crate::plan::host::operations::ApStarPlan::default().with_u(&[
                    1,
                    ad,
                    u64::from(an),
                ]);
            }
            Ok(true)
        }
        2 => {
            let mut ra = crate::plan::host::operations::ApStarPlan {
                action: 2,
                value: a.value,
                ..Default::default()
            };
            operations::pg_star_plan(&mut ra)?;
            let [tfn_id, ffn, cfn, sfn, dfn, tty] = [
                ra.action,
                ra.value,
                ra.flags,
                ra.serialize_fn,
                ra.deserialize_fn,
                ra.transition_type,
            ];
            let ti = pg::type_layout(tty as u32)?;
            let (tl, bv) = (ti.len, ti.byval != 0);
            let is_vol = |oid: u64| -> Result<bool, SiftError> {
                Ok(oid != 0
                    && (unsafe { pg_try_call(|| (func_volatile((oid) as u32)) as i64 as u64) }?
                        as u8)
                        == b'v')
            };
            let is_ps = |oid: u64| -> Result<bool, SiftError> {
                Ok(oid == 0
                    || (unsafe { pg_try_call(|| (func_parallel((oid) as u32)) as i64 as u64) }?
                        as u8)
                        == b's')
            };
            let agg_oid = a.value;
            let vol = is_vol(tfn_id)? || is_vol(ffn)?;
            let par =
                is_ps(agg_oid)? && is_ps(tfn_id)? && is_ps(cfn)? && is_ps(sfn)? && is_ps(dfn)?;
            let pgcat =
                unsafe { pg_try_call(|| (get_func_namespace((agg_oid) as u32)) as u64) }? == 11;
            let osa = !a.plan.is_null()
                && crate::plan::host::invoke::bool_ptr(
                    sift_agg_osa_shippable as *mut sift_abi::PgNode,
                    a.plan.cast(),
                )? != 0;
            a.action = u64::from(vol)
                | (u64::from(cfn != 0) << 1)
                | (u64::from(is_polymorphic(tty as u32)) << 2)
                | (u64::from(is_vol(cfn)?) << 3)
                | (u64::from(tty == 2281) << 4)
                | (u64::from(sfn != 0 && dfn != 0) << 5)
                | (u64::from(par) << 6)
                | (u64::from(pgcat) << 7)
                | (u64::from(!bv && tl <= 0) << 8)
                | (u64::from(osa) << 9);
            a.plan = if pgcat {
                (unsafe {
                    pg_try_call(|| (get_func_name((agg_oid) as u32)).cast::<sift_abi::PgNode>())
                }?)
                .cast()
            } else {
                ptr::null_mut()
            };
            Ok(true)
        }
        8 => {
            let rel = a.plan;
            let tbl = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_TABLE);
            let rid = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_RELOID);
            let ix = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_INDEX);
            let ops = fd_ptr(rel.cast_const().cast(), FD_SIFTAGGREL_OPS);
            let np = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_NUMERIC_PATHS);
            let ic = fd_get(rel.cast_const().cast(), FD_SIFTAGGREL_INT_CASTS);
            let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
            let leaf: i64 = if jb.is_null() {
                -1
            } else if a.value != 0 {
                let ml = fd_ptr(jb, FD_SIFTJSONBOPS_MEMBER_LEAF);
                if !ml.is_null() {
                    invoke::int_u32_int_ptr(ml, rid, a.kind as u64, a.input.cast())? as i64
                } else {
                    -1
                }
            } else {
                let kl = fd_ptr(jb, FD_SIFTJSONBOPS_KEY_LEAF);
                let oid = if !tbl.is_null() {
                    rid
                } else {
                    fd_get(ix, FD_INDEXOPTINFO_INDEXOID)
                };
                invoke::int_u32_bool_int_ptr(
                    kl,
                    oid,
                    u64::from(!tbl.is_null()),
                    a.kind as u64,
                    a.input.cast(),
                )? as i64
            };
            let d = if leaf >= 0 {
                let lvs = unsafe {
                    pg_try_call(|| (sift_agg_rel_leaves(rel.cast())).cast::<sift_abi::PgNode>())
                }?;
                u2p(fd_get(lvs, FD_SIFTCOLSCHEMA_COLS) + (leaf as u64) * struct_size(SZ_SIFTCOLDEF))
            } else {
                ptr::null_mut()
            };
            let [ev, pc, ke, kp] = if !jb.is_null() {
                fd_batch(
                    jb,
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
                let pa = fd_get(d, FD_SIFTCOLDEF_PARENT);
                let k = fd_get(d, FD_SIFTCOLDEF_KIND);
                let st = fd_get(d, FD_SIFTCOLDEF_STORE);
                let ty = fd_get(d, FD_SIFTCOLDEF_TYPE);
                let fl = fd_get(d, FD_SIFTCOLDEF_FLAGS);
                let ln = fd_get(d, FD_SIFTCOLDEF_LANE);
                let pth = fd_ptr(d, FD_SIFTCOLDEF_PATH);
                let has_p = !pth.is_null() && unsafe { *pth.cast::<u8>() } != 0;
                let hk = st != 5 && has_p && ln == 0 && (fl & 0x60) == 0;
                (pa as i16 as u16, k, st, ty, fl, hk)
            } else {
                ((-1i16) as u16, 0, 0, 0, 0, false)
            };
            let b = u64::from(!tbl.is_null())
                | (u64::from(!jb.is_null()) << 1)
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
            *a = crate::plan::host::operations::ApStarPlan::default().with_u(&[
                (leaf as u32 as u64) | (u64::from(dpar) << 32),
                b,
                dpack,
            ]);
            Ok(true)
        }
        9 => {
            let q = a.plan;
            let kind = int_val(q.cast(), 0);
            let att = int_val(q.cast(), 1);
            let ops = unsafe {
                pg_try_call(|| {
                    (sift_store_ops_require((a.value) as u32, a.flags != 0))
                        .cast::<sift_abi::PgNode>()
                })
            }?;
            let jb = field_pointer(ops, FD_SIFTSTOREOPS_JSONB);
            let kl = field_pointer(jb, FD_SIFTJSONBOPS_KEY_LEAF);
            let key = if kind == 3 {
                ptr::null_mut()
            } else {
                field_pointer(list_node(q.cast(), 2), FD_STRING_SVAL)
            };
            let leaf: i64 = if !key.is_null() {
                let dup = copy_string(key.cast())?;
                let snode = pg::make_string(dup, 0)?;
                let l1 = pg::list1(snode)?;
                invoke::int_u32_bool_int_ptr(kl, a.value, u64::from(a.flags != 0), att as u64, l1)?
                    as i64
            } else {
                int_val(q.cast(), 2)
            };
            let nk_ptr = a.expression.cast::<c_int>();
            let idx = unsafe {
                let cur = *nk_ptr;
                *nk_ptr = cur + 1;
                cur as u64
            };
            let sk = a
                .input
                .wrapping_byte_add((idx * struct_size(SZ_SCANKEYDATA)) as usize);
            unsafe {
                sift_pg_base::guard::opt_slice_mut(
                    sk.cast::<u8>(),
                    struct_size(SZ_SCANKEYDATA) as usize,
                )
                .fill(0);
            }
            let (strat, arg) = if key.is_null() {
                let st = int_val(q.cast(), 3) as u64;
                let nn = u64::from(int_val(q.cast(), 4) as u32);
                (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
            } else if kind == 1 {
                (30u64, (cstr_to_text(key.cast())?) as usize as u64)
            } else {
                let mask = int_val(q.cast(), 3) as u32 as u64;
                (32u64, ((leaf as u64) << 16) | mask)
            };
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_ATTNO, att as u64);
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_STRATEGY, strat);
            fd_set(sk.cast(), FD_SCANKEYDATA_SK_ARGUMENT, arg);
            Ok(true)
        }
        10 if a.kind == 6 || a.kind == 7 => {
            let idx = a.value * star::SIFT_STAR_MAX_PAY as u64 + a.flags;
            let base = fd_addr(a.plan.cast(), FD_AGGPLAN_DIM_PEXPR);
            if a.kind == 6 {
                a.plan = u2p(arr_rw(base, 8, idx, false, 0)).cast();
            } else {
                arr_rw(base, 8, idx, true, (a.input) as usize as u64);
            }
            Ok(true)
        }
        10 if a.kind == 11 => {
            let mut col = [0u64; 16];
            crate::plan::host::invoke::bool_u32_i32_ptr(
                sift_agg_vec_type as *mut sift_abi::PgNode,
                a.value,
                a.flags,
                col.as_mut_ptr().cast(),
            )?;
            a.kind = fd_get(col.as_ptr().cast(), FD_SIFTAGGINCOL_SCALE) as i64;
            Ok(true)
        }
        11 if a.kind == 3 => {
            let cr = a.input;
            if a.attribute == 3 {
                let opc = unsafe {
                    pg_try_call(|| (GetDefaultOpClass((23) as u32, (403) as u32)) as u64)
                }?;
                let fam = unsafe { pg_try_call(|| (get_opclass_family((opc) as u32)) as u64) }?;
                let oa = pg::operator_strategy(a.value, fam)?;
                a.action = oa;
                return Ok(true);
            }
            if cr.is_null() && a.attribute == 0 {
                let natts = fd_get(a.plan.cast_const().cast(), FD_SIFTSTORESCHEMA_NATTS) as i64;
                let att = a.flags as i64;
                let af = fd_ptr(a.plan.cast_const().cast(), FD_SIFTSTORESCHEMA_ATT_FIRST);
                let in_st =
                    att > 0 && att <= natts && (arr_rw(af, 4, att as u64, false, 1) as i64) >= 0;
                let ex = in_st
                    && crate::plan::host::invoke::bool_ptr_i16(
                        sift_store_table_col_exact as *mut sift_abi::PgNode,
                        a.plan.cast(),
                        att as u64,
                    )? != 0;
                a.action = u64::from(in_st) | (u64::from(ex) << 1);
                return Ok(true);
            }
            let _ = (
                sift_col_rel as *const sift_abi::PgNode,
                sift_col_numeric_key_fits as *const sift_abi::PgNode,
                sift_store_ops_require as *const sift_abi::PgNode,
            );
            Ok(false)
        }
        _ => Ok(false),
    }
}
pub fn plan_hooks(a: &mut crate::plan::host::operations::ApPlanHooks) -> Result<bool, SiftError> {
    unsafe {
        match (a.action, a.hook) {
            (1, 0) => {
                let (cc, ic) = (a.kind as usize, a.index);
                let mut v = [0u64; 8];
                let mut n = [
                    false,
                    false,
                    a.store.is_null(),
                    a.descriptor.is_null(),
                    !(cc > 4 && !a.context.is_null()),
                    true,
                    true,
                    true,
                ];
                v[0] = (pg_try_call(|| {
                    (cstring_to_text_with_len(a.statement.cast(), (a.count) as i32))
                        .cast::<sift_abi::PgNode>()
                })?) as usize as u64;
                v[1] = u64::from(a.flags != 0);
                if !a.store.is_null() {
                    v[2] = (cstr_to_text(a.store.cast())?) as usize as u64;
                }
                if !a.descriptor.is_null() {
                    v[3] = (pg_try_call(|| {
                        (cstring_to_text_with_len(a.descriptor.cast(), (a.hash) as i32))
                            .cast::<sift_abi::PgNode>()
                    })?) as usize as u64;
                }
                if cc > 4 && !a.context.is_null() {
                    v[4] = (cstr_to_text(a.context.cast())?) as usize as u64;
                }
                if a.cost > 0.0 && a.cost.is_finite() {
                    v[cc] = a.cost.to_bits();
                    n[cc] = false;
                }
                if a.rows >= 0.0 {
                    v[cc + 1] = a.rows.to_bits();
                    n[cc + 1] = false;
                }
                if ic >= 0 && !a.parameters.is_null() {
                    v[ic as usize] = (cstr_to_text(a.parameters.cast())?) as usize as u64;
                    n[ic as usize] = false;
                }
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 3) => {
                let rsi = field_pointer(a.query, FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO);
                pg_try_call(|| {
                    InitMaterializedSRF(a.query.cast(), (0) as u32);
                })?;
                let sr = fd_ptr(rsi.cast_const().cast(), FD_RETURNSETINFO_SETRESULT);
                let sd = fd_ptr(rsi.cast_const().cast(), FD_RETURNSETINFO_SETDESC);
                let tys: [u32; 4] = [25, 25, 25, 25];
                pg_try_call(|| {
                    sift_api_check_desc(
                        sd.cast(),
                        tys.as_ptr().cast_mut().cast(),
                        (3) as i32,
                        (4) as i32,
                    );
                })?;
                a.query = sr.cast();
                a.sql = sd.cast();
                Ok(true)
            }
            (1, 4) => {
                let cat = if a.flags != 0 {
                    c"limit".as_ptr()
                } else {
                    c"semantic".as_ptr()
                };
                let v = [
                    (cstr_to_text(a.statement.cast())?) as usize as u64,
                    (cstr_to_text(cat.cast_mut().cast())?) as usize as u64,
                    (cstr_to_text(a.store.cast())?) as usize as u64,
                    (cstr_to_text(a.descriptor.cast())?) as usize as u64,
                ];
                let n = [false; 4];
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 8) => {
                let r = pg::context_zero(a.query.cast(), 16)?;
                let own = crate::plan::host::invoke::ptr_ptr_ptr_ptr(
                    sift_rs_own as *mut sift_abi::PgNode,
                    a.query.cast(),
                    a.sql.cast(),
                    a.statement.cast(),
                )?;
                *r.cast::<*mut sift_abi::PgNode>() = own;
                *r.cast::<*mut sift_abi::PgNode>().add(1) = a.sql.cast();
                a.query = r.cast();
                Ok(true)
            }
            (2, 8) => {
                a.action = u64::from(memo_publish(a.query.cast(), a.sql.cast())?);
                Ok(true)
            }
            (2, 2) => {
                let ra = plan_hook(99)?;
                let slots = ra.query.cast::<SpecsMemoSlot>();
                let target = sift_pg_base::cstr::cstr_bytes(a.query.cast());
                for i in 0..8 {
                    let s = &mut *slots.add(i);
                    if !s.cx.is_null()
                        && s.index == a.flags as u32
                        && sift_pg_base::cstr::cstr_bytes(s.text.cast()) == target
                    {
                        s.used = pg_try_call(|| (sift_cache_tick()) as u64)?;
                        a.query = s.specs.cast();
                        return Ok(true);
                    }
                }
                a.query = ptr::null_mut();
                Ok(true)
            }
            (2, 3) => {
                plan_hook(98)?;
                let g0 = snapshot::planner_settings();
                a.query = (pg_try_call(|| {
                    (sift_cache_create_context_in(
                        g0.current_context.cast(),
                        c"sift cache scope specs".as_ptr().cast_mut().cast(),
                    ))
                    .cast::<sift_abi::PgNode>()
                })?)
                .cast();
                Ok(true)
            }
            (2, 4) => {
                let ra = plan_hook(97)?;
                let slot = ra.action as usize;
                let s = &mut *ra.query.cast::<SpecsMemoSlot>().add(slot);
                if memo_publish(core::ptr::from_mut(s).cast(), a.query.cast())? {
                    s.index = a.flags as u32;
                    s.text = a.sql.cast();
                    s.specs = a.statement;
                } else {
                    s.index = 0;
                    s.text = ptr::null_mut();
                    s.specs = ptr::null_mut();
                }
                a.action = slot as u64;
                Ok(true)
            }
            (2, 5) => {
                let ra = plan_hook(96)?;
                let g = ra.action;
                let slots = ra.query.cast::<LegsMemoSlot>();
                for i in 0..4 {
                    let s = &mut *slots.add(i);
                    if !s.cx.is_null()
                        && s.gen_id == g
                        && s.index == a.flags as u32
                        && s.scope == a.kind as c_int
                    {
                        s.used = pg_try_call(|| (sift_cache_tick()) as u64)?;
                        sift_pg_base::guard::copy_opt(
                            s.legs.as_ptr(),
                            a.query.cast::<SiftScopeLeg>(),
                            2,
                        );
                        *a = crate::plan::host::operations::ApPlanHooks::default()
                            .with_u(&[1, g])
                            .with_i(&[i64::from(s.n)]);
                        return Ok(true);
                    }
                }
                *a = crate::plan::host::operations::ApPlanHooks::default().with_u(&[0, g]);
                Ok(true)
            }
            (2, 6) => {
                sift_pg_base::guard::opt_slice_mut(
                    a.sql.cast::<u8>(),
                    2 * mem::size_of::<SiftScopeLeg>(),
                )
                .fill(0);
                let n = crate::plan::host::invoke::int_ptr_int_ptr(
                    sift_scope_legs_find as *mut sift_abi::PgNode,
                    a.query.cast(),
                    a.kind as u64,
                    a.sql.cast(),
                )? as i64;
                let mut ra = crate::plan::host::operations::ApPlanHooks {
                    action: 2,
                    hook: 95,
                    flags: a.flags,
                    ..Default::default()
                };
                operations::pg_plan_hooks(&mut ra)?;
                *a = crate::plan::host::operations::ApPlanHooks::default()
                    .with_u(&[ra.action])
                    .with_i(&[n]);
                Ok(true)
            }
            (2, 7) => {
                let ra = plan_hook(94)?;
                let slot = ra.action as usize;
                let s = &mut *ra.query.cast::<LegsMemoSlot>().add(slot);
                let g0 = snapshot::planner_settings();
                let cx = pg_try_call(|| {
                    (sift_cache_create_context_in(
                        g0.current_context.cast(),
                        c"sift cache scope legs".as_ptr().cast_mut().cast(),
                    ))
                    .cast::<sift_abi::PgNode>()
                })?;
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx.cast());
                let mut cp = [
                    *a.query.cast::<SiftScopeLeg>(),
                    *a.query.cast::<SiftScopeLeg>().add(1),
                ];
                for leg in cp.iter_mut().take(a.index as usize) {
                    leg.pred = pg::ast_copy(leg.pred.cast())?.cast();
                    leg.via_pred = pg::ast_copy(leg.via_pred.cast())?.cast();
                }
                drop(_mcxt);
                if memo_publish(core::ptr::from_mut(s).cast(), cx)? {
                    s.index = a.flags as u32;
                    s.scope = a.kind as c_int;
                    s.gen_id = a.count;
                    s.n = a.index as c_int;
                    s.legs = cp;
                } else {
                    sift_pg_base::guard::opt_slice_mut(
                        s.legs.as_mut_ptr().cast::<u8>(),
                        mem::size_of_val(&s.legs),
                    )
                    .fill(0);
                    s.index = 0;
                    s.n = 0;
                }
                Ok(true)
            }
            (3, 4) => {
                let ctes = fd_ptr(
                    field_pointer(a.statement, FD_CTEWALK_MEMO)
                        .cast_const()
                        .cast(),
                    FD_SCANMEMO_CTES,
                );
                let k = CteKey {
                    owner: a.query.cast_const().cast(),
                    cte: a.sql.cast_const().cast(),
                };
                a.action = u64::from(
                    !pg_try_call(|| {
                        (hash_search(
                            ctes.cast(),
                            (&raw const k).cast_mut().cast(),
                            (0) as i32,
                            core::ptr::null_mut(),
                        ))
                        .cast::<sift_abi::PgNode>()
                    })?
                    .is_null(),
                );
                Ok(true)
            }
            (4, 2) => {
                let q = a.query;
                let (np, nv) = (a.flags as usize, a.count as usize);
                sift_pg_base::guard::opt_slice_mut(
                    q.cast::<u8>(),
                    struct_size(SZ_SIFTAGGCARDQUERY) as usize,
                )
                .fill(0);
                let preds = fd_addr(q.cast(), FD_SIFTAGGCARDQUERY_PREDS);
                let eq = fd_addr(q.cast(), FD_SIFTAGGCARDQUERY_EQ);
                let vals = if nv > 0 {
                    let b = pg::alloc((nv * 8) as u64)?;
                    sift_pg_base::guard::copy_opt(a.statement.cast::<u8>(), b.cast::<u8>(), nv * 8);
                    b
                } else {
                    ptr::null_mut()
                };
                fd_set_ptr(q.cast(), FD_SIFTAGGCARDQUERY_Q_PREDS, preds);
                fd_set(q.cast(), FD_SIFTAGGCARDQUERY_Q_NPREDS, np as u64);
                fd_set(q.cast(), FD_SIFTAGGCARDQUERY_Q_LEAD_COL, (-1i64) as u64);
                fd_set(
                    q.cast(),
                    FD_SIFTAGGCARDQUERY_Q_HAS_UNCOVERED,
                    u64::from(!a.store.is_null()),
                );
                fd_set_ptr(q.cast(), FD_SIFTAGGCARDQUERY_REST, a.store);
                fd_set_ptr(q.cast(), FD_SIFTAGGCARDQUERY_VALS, vals);
                fd_set(q.cast(), FD_SIFTAGGCARDQUERY_NVALS, nv as u64);
                fd_set(q.cast(), FD_SIFTAGGCARDQUERY_CAP, nv as u64);
                let psz = struct_size(SZ_SIFTCARDPRED) as usize;
                let offs = a.context.cast::<[usize; 2]>();
                for i in 0..np {
                    let dst = preds.cast::<u8>().add(i * psz);
                    let src = a.sql.cast::<u8>().add(i * psz);
                    sift_pg_base::guard::copy_opt(src, dst, psz);
                    let eq_i = ptr::read_unaligned(a.descriptor.cast::<u64>().add(i));
                    arr_rw(eq, 8, i as u64, true, eq_i);
                    let [off, cnt] = *offs.add(i);
                    if cnt > 0 {
                        fd_set(
                            dst.cast(),
                            FD_SIFTCARDPRED_VALS,
                            p2u(vals) + (off * 8) as u64,
                        );
                        fd_set(dst.cast(), FD_SIFTCARDPRED_NVALS, cnt as u64);
                    }
                }
                Ok(true)
            }
            (4, 3) => {
                let g3 = snapshot::planner_constants();
                let dsz = ((g3.store_sizes >> 32) & 0xFFFF) as usize;
                let deriv = fd_addr(a.sql.cast(), FD_SIFTAGGSPEC_DERIVE)
                    .cast::<u8>()
                    .add(a.kind as usize * dsz);
                let mut item = [0u64; 1024];
                pg_try_call(|| {
                    sift_agg_pgexpr_item(a.sql.cast(), deriv.cast(), item.as_mut_ptr().cast());
                })?;
                let hdr = &*item.as_ptr().cast::<SiftAggPgItemHdr>();
                let qc = pg::qual_cost(hdr.expr.cast(), a.query.cast(), 0)?;
                let mut rd = a.statement;
                let fliha = i64::from(consts::FIRST_LOW_INVALID_HEAP_ATT);
                let col_sz = struct_size(SZ_SIFTAGGCOL) as usize;
                let cols_base = item
                    .as_ptr()
                    .cast::<u8>()
                    .add(mem::size_of::<SiftAggPgItemHdr>());
                for j in 0..hdr.nin as usize {
                    let c = cols_base.add(j * col_sz).cast::<c_void>();
                    let src = fd_get(c.cast(), FD_SIFTAGGCOL_SRC);
                    let att = fd_get(c.cast(), FD_SIFTAGGCOL_ATTNO);
                    if src == 0 && (att as i64) > 0 {
                        rd = (pg::bms_add_member(rd.cast(), (att as i64) - fliha)?).cast();
                    }
                }
                let g0 = snapshot::planner_settings();
                *a = crate::plan::host::operations::ApPlanHooks::default()
                    .ptrs((rd,))
                    .with_d(&[qc.per_tuple + f64::from(hdr.nin) * g0.operator_cost]);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
fn int_val(q: *mut sift_abi::PgNode, i: i64) -> i64 {
    inspect::integer_value(list_node(q.cast(), i).cast()) as i64
}
fn put_values(
    a: &crate::plan::host::operations::ApPlanHooks,
    v: &[u64],
    n: &[bool],
) -> Result<(), SiftError> {
    unsafe {
        pg_try_call(|| {
            tuplestore_putvalues(
                a.query.cast(),
                a.sql.cast(),
                v.as_ptr().cast_mut().cast(),
                n.as_ptr().cast_mut().cast(),
            );
        })
    }?;
    Ok(())
}

fn plan_hook(hook: u64) -> Result<crate::plan::host::operations::ApPlanHooks, SiftError> {
    let mut ra = crate::plan::host::operations::ApPlanHooks {
        action: 2,
        hook,
        ..Default::default()
    };
    operations::pg_plan_hooks(&mut ra)?;
    Ok(ra)
}
