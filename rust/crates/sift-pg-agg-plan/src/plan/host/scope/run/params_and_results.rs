use crate::plan::abi::star;
use crate::plan::consts;
use crate::plan::host::client::fd_get;
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::fd_set;
use crate::plan::host::client::fd_set_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::list_node;
use crate::plan::host::inlines::copy_string;
use crate::plan::host::scope::run::*;
use crate::plan::host::snapshot;
use crate::plan::host::{inspect, invoke, operations, pg};
use core::ffi::c_void;
use core::mem;
pub fn star_plan(a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match a.u[0] {
        1 if fd_get(a.p[0], FD_PARAM_PARAMKIND) != 1 => {
            let pk = fd_get(a.p[0], FD_PARAM_PARAMKIND);
            if pk != 0 || a.p[2].is_null() {
                a.u[0] = if pk == 0 && a.i[0] != 0 { 2 } else { 0 };
                return Ok(true);
            }
            let (mut ad, mut an) = (0u64, false);
            if invoke::bool_ptr_ptr_ptr_ptr(
                sift_agg_param_value as *mut c_void,
                a.p[2],
                a.p[0],
                (&raw mut ad).cast(),
                (&raw mut an).cast(),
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
            let ti = pg::type_layout(tty as u32)?;
            let (tl, bv) = (ti.len, ti.byval != 0);
            let is_vol =
                |oid: u64| -> Result<bool, SiftError> {
                    Ok(oid != 0
                        && (invoke::char_u32(func_volatile as *mut c_void, oid)? as u8) == b'v')
                };
            let is_ps =
                |oid: u64| -> Result<bool, SiftError> {
                    Ok(oid == 0
                        || (invoke::char_u32(func_parallel as *mut c_void, oid)? as u8) == b's')
                };
            let agg_oid = a.u[1];
            let vol = is_vol(tfn_id)? || is_vol(ffn)?;
            let par =
                is_ps(agg_oid)? && is_ps(tfn_id)? && is_ps(cfn)? && is_ps(sfn)? && is_ps(dfn)?;
            let pgcat = invoke::u32_u32(get_func_namespace as *mut c_void, agg_oid)? == 11;
            let osa = !a.p[0].is_null()
                && invoke::bool_ptr(sift_agg_osa_shippable as *mut c_void, a.p[0])? != 0;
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
                invoke::ptr_u32(get_func_name as *mut c_void, agg_oid)?
            } else {
                ptr::null_mut()
            };
            Ok(true)
        }
        8 => {
            let rel = a.p[0];
            let tbl = fd_ptr(rel, FD_SIFTAGGREL_TABLE);
            let rid = fd_get(rel, FD_SIFTAGGREL_RELOID);
            let ix = fd_ptr(rel, FD_SIFTAGGREL_INDEX);
            let ops = fd_ptr(rel, FD_SIFTAGGREL_OPS);
            let np = fd_get(rel, FD_SIFTAGGREL_NUMERIC_PATHS);
            let ic = fd_get(rel, FD_SIFTAGGREL_INT_CASTS);
            let jb = fd_ptr(ops, FD_SIFTSTOREOPS_JSONB);
            let leaf: i64 = if jb.is_null() {
                -1
            } else if a.u[1] != 0 {
                let ml = fd_ptr(jb, FD_SIFTJSONBOPS_MEMBER_LEAF);
                if !ml.is_null() {
                    invoke::int_u32_int_ptr(ml, rid, a.i[0] as u64, a.p[1])? as i64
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
                    a.i[0] as u64,
                    a.p[1],
                )? as i64
            };
            let d = if leaf >= 0 {
                let lvs = invoke::ptr_ptr(sift_agg_rel_leaves as *mut c_void, rel)?;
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
            let ops = invoke::ptr_u32_bool(
                sift_store_ops_require as *mut c_void,
                a.u[1],
                u64::from(a.u[2] != 0),
            )?;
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
                invoke::int_u32_bool_int_ptr(kl, a.u[1], u64::from(a.u[2] != 0), att as u64, l1)?
                    as i64
            } else {
                int_val(q, 2)
            };
            let nk_ptr = a.p[2].cast::<c_int>();
            let idx = unsafe {
                let cur = *nk_ptr;
                *nk_ptr = cur + 1;
                cur as u64
            };
            let sk = a.p[1].wrapping_byte_add((idx * struct_size(SZ_SCANKEYDATA)) as usize);
            unsafe { ptr::write_bytes(sk.cast::<u8>(), 0, struct_size(SZ_SCANKEYDATA) as usize) };
            let (strat, arg) = if key.is_null() {
                let st = int_val(q, 3) as u64;
                let nn = u64::from(int_val(q, 4) as u32);
                (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
            } else if kind == 1 {
                (30u64, (cstr_to_text(key.cast())?) as usize as u64)
            } else {
                let mask = int_val(q, 3) as u32 as u64;
                (32u64, ((leaf as u64) << 16) | mask)
            };
            fd_set(sk, FD_SCANKEYDATA_SK_ATTNO, att as u64);
            fd_set(sk, FD_SCANKEYDATA_SK_STRATEGY, strat);
            fd_set(sk, FD_SCANKEYDATA_SK_ARGUMENT, arg);
            Ok(true)
        }
        10 if a.i[0] == 6 || a.i[0] == 7 => {
            let idx = a.u[1] * star::SIFT_STAR_MAX_PAY as u64 + a.u[2];
            let base = fd_addr(a.p[0], FD_AGGPLAN_DIM_PEXPR);
            if a.i[0] == 6 {
                a.p[0] = u2p(arr_rw(base, 8, idx, false, 0));
            } else {
                arr_rw(base, 8, idx, true, (a.p[1]) as usize as u64);
            }
            Ok(true)
        }
        10 if a.i[0] == 11 => {
            let mut col = [0u64; 16];
            invoke::bool_u32_i32_ptr(
                sift_agg_vec_type as *mut c_void,
                a.u[1],
                a.u[2],
                col.as_mut_ptr().cast(),
            )?;
            a.i[0] = fd_get(col.as_ptr().cast(), FD_SIFTAGGINCOL_SCALE) as i64;
            Ok(true)
        }
        11 if a.i[0] == 3 => {
            let cr = a.p[1];
            if a.i[1] == 3 {
                let opc = invoke::u32_u32_u32(GetDefaultOpClass as *mut c_void, 23, 403)?;
                let fam = invoke::u32_u32(get_opclass_family as *mut c_void, opc)?;
                let oa = pg::operator_strategy(a.u[1], fam)?;
                a.u[0] = oa;
                return Ok(true);
            }
            if cr.is_null() && a.i[1] == 0 {
                let natts = fd_get(a.p[0], FD_SIFTSTORESCHEMA_NATTS) as i64;
                let att = a.u[2] as i64;
                let af = fd_ptr(a.p[0], FD_SIFTSTORESCHEMA_ATT_FIRST);
                let in_st =
                    att > 0 && att <= natts && (arr_rw(af, 4, att as u64, false, 1) as i64) >= 0;
                let ex = in_st
                    && invoke::bool_ptr_i16(
                        sift_store_table_col_exact as *mut c_void,
                        a.p[0],
                        att as u64,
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
                v[0] =
                    (invoke::ptr_ptr_int(cstring_to_text_with_len as *mut c_void, a.p[2], a.u[3])?)
                        as usize as u64;
                v[1] = u64::from(a.u[2] != 0);
                if !a.p[3].is_null() {
                    v[2] = (cstr_to_text(a.p[3])?) as usize as u64;
                }
                if !a.p[4].is_null() {
                    v[3] = (invoke::ptr_ptr_int(
                        cstring_to_text_with_len as *mut c_void,
                        a.p[4],
                        a.u[4],
                    )?) as usize as u64;
                }
                if cc > 4 && !a.p[5].is_null() {
                    v[4] = (cstr_to_text(a.p[5])?) as usize as u64;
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
                    v[ic as usize] = (cstr_to_text(a.p[6])?) as usize as u64;
                    n[ic as usize] = false;
                }
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 3) => {
                let rsi = field_pointer(a.p[0], FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO);
                invoke::void_ptr_u32(InitMaterializedSRF as *mut c_void, a.p[0], 0)?;
                let sr = fd_ptr(rsi, FD_RETURNSETINFO_SETRESULT);
                let sd = fd_ptr(rsi, FD_RETURNSETINFO_SETDESC);
                let tys: [u32; 4] = [25, 25, 25, 25];
                invoke::void_ptr_ptr_int_int(
                    sift_api_check_desc as *mut c_void,
                    sd,
                    tys.as_ptr().cast_mut().cast(),
                    3,
                    4,
                )?;
                a.p[0] = sr;
                a.p[1] = sd;
                Ok(true)
            }
            (1, 4) => {
                let cat = if a.u[2] != 0 {
                    c"limit".as_ptr()
                } else {
                    c"semantic".as_ptr()
                };
                let v = [
                    (cstr_to_text(a.p[2])?) as usize as u64,
                    (cstr_to_text(cat.cast_mut().cast())?) as usize as u64,
                    (cstr_to_text(a.p[3])?) as usize as u64,
                    (cstr_to_text(a.p[4])?) as usize as u64,
                ];
                let n = [false; 4];
                put_values(a, &v, &n)?;
                Ok(true)
            }
            (1, 8) => {
                let r = pg::context_zero(a.p[0], 16)?;
                let own =
                    invoke::ptr_ptr_ptr_ptr(sift_rs_own as *mut c_void, a.p[0], a.p[1], a.p[2])?;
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
                        s.used = invoke::u64(sift_cache_tick as *mut c_void)?;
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
                let g0 = snapshot::planner_settings();
                a.p[0] = invoke::ptr_ptr_ptr(
                    sift_cache_create_context_in as *mut c_void,
                    g0.current_context,
                    c"sift cache scope specs".as_ptr().cast_mut().cast(),
                )?;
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
                        s.used = invoke::u64(sift_cache_tick as *mut c_void)?;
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
                ptr::write_bytes(a.p[1].cast::<u8>(), 0, 2 * mem::size_of::<SiftScopeLeg>());
                let n = invoke::int_ptr_int_ptr(
                    sift_scope_legs_find as *mut c_void,
                    a.p[0],
                    a.i[0] as u64,
                    a.p[1],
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
                let g0 = snapshot::planner_settings();
                let cx = invoke::ptr_ptr_ptr(
                    sift_cache_create_context_in as *mut c_void,
                    g0.current_context,
                    c"sift cache scope legs".as_ptr().cast_mut().cast(),
                )?;
                let old = pg::switch(cx);
                let mut cp = [
                    *a.p[0].cast::<SiftScopeLeg>(),
                    *a.p[0].cast::<SiftScopeLeg>().add(1),
                ];
                for leg in cp.iter_mut().take(a.i[1] as usize) {
                    leg.pred = pg::ast_copy(leg.pred)?;
                    leg.via_pred = pg::ast_copy(leg.via_pred)?;
                }
                let _ = pg::switch(old);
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
                let ctes = fd_ptr(field_pointer(a.p[2], FD_CTEWALK_MEMO), FD_SCANMEMO_CTES);
                let k = CteKey {
                    owner: a.p[0],
                    cte: a.p[1],
                };
                a.u[0] = u64::from(
                    !invoke::ptr_ptr_ptr_int_ptr(
                        hash_search as *mut c_void,
                        ctes,
                        (&raw const k).cast_mut().cast(),
                        0,
                        core::ptr::null_mut(),
                    )?
                    .is_null(),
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
                    let b = pg::alloc((nv * 8) as u64)?;
                    ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), b.cast::<u8>(), nv * 8);
                    b
                } else {
                    ptr::null_mut()
                };
                fd_set_ptr(q, FD_SIFTAGGCARDQUERY_Q_PREDS, preds);
                fd_set(q, FD_SIFTAGGCARDQUERY_Q_NPREDS, np as u64);
                fd_set(q, FD_SIFTAGGCARDQUERY_Q_LEAD_COL, (-1i64) as u64);
                fd_set(
                    q,
                    FD_SIFTAGGCARDQUERY_Q_HAS_UNCOVERED,
                    u64::from(!a.p[3].is_null()),
                );
                fd_set_ptr(q, FD_SIFTAGGCARDQUERY_REST, a.p[3]);
                fd_set_ptr(q, FD_SIFTAGGCARDQUERY_VALS, vals);
                fd_set(q, FD_SIFTAGGCARDQUERY_NVALS, nv as u64);
                fd_set(q, FD_SIFTAGGCARDQUERY_CAP, nv as u64);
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
                let deriv = fd_addr(a.p[1], FD_SIFTAGGSPEC_DERIVE)
                    .cast::<u8>()
                    .add(a.i[0] as usize * dsz);
                let mut item = [0u64; 1024];
                invoke::void_ptr_ptr_ptr(
                    sift_agg_pgexpr_item as *mut c_void,
                    a.p[1],
                    deriv.cast(),
                    item.as_mut_ptr().cast(),
                )?;
                let hdr = &*item.as_ptr().cast::<SiftAggPgItemHdr>();
                let qc = pg::qual_cost(hdr.expr, a.p[0], 0)?;
                let mut rd = a.p[2];
                let fliha = i64::from(consts::FIRST_LOW_INVALID_HEAP_ATT);
                let col_sz = struct_size(SZ_SIFTAGGCOL) as usize;
                let cols_base = item
                    .as_ptr()
                    .cast::<u8>()
                    .add(mem::size_of::<SiftAggPgItemHdr>());
                for j in 0..hdr.nin as usize {
                    let c = cols_base.add(j * col_sz).cast::<c_void>();
                    let src = fd_get(c, FD_SIFTAGGCOL_SRC);
                    let att = fd_get(c, FD_SIFTAGGCOL_ATTNO);
                    if src == 0 && (att as i64) > 0 {
                        rd = pg::bms_add_member(rd, (att as i64) - fliha)?;
                    }
                }
                let g0 = snapshot::planner_settings();
                *a = SiftApArgs::default()
                    .ptrs((rd,))
                    .with_d(&[qc.per_tuple + f64::from(hdr.nin) * g0.operator_cost]);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
fn int_val(q: *mut c_void, i: i64) -> i64 {
    inspect::integer_value(list_node(q.cast(), i).cast()) as i64
}
fn put_values(a: &SiftApArgs, v: &[u64], n: &[bool]) -> Result<(), SiftError> {
    invoke::void_ptr_ptr_ptr_ptr(
        tuplestore_putvalues as *mut c_void,
        a.p[0],
        a.p[1],
        v.as_ptr().cast_mut().cast(),
        n.as_ptr().cast_mut().cast(),
    )?;
    Ok(())
}
