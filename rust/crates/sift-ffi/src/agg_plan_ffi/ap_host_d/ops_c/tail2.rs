#![allow(unused_imports, unused_variables, unused_mut)]
use super::*;

pub(super) fn handle_part(op: u32, a: &mut SiftApArgs) -> Result<bool, SiftError> {
    match op {
        305 => match a.u[0] {
            1 if fd_get(a.p[0], FD_PARAM_PARAMKIND) != 1 => {
                // PARAM_EXEC == 1, PARAM_EXTERN == 0
                let pk = fd_get(a.p[0], FD_PARAM_PARAMKIND);
                if pk != 0 || a.p[2].is_null() {
                    a.u[0] = if pk == 0 && a.i[0] != 0 { 2 } else { 0 };
                    return Ok(true);
                }
                let (mut ad, mut an) = (0u64, false);
                if tfn(
                    149,
                    sift_agg_param_value as *mut c_void,
                    &[
                        p2u(a.p[2]),
                        p2u(a.p[0]),
                        p2u((&mut ad as *mut u64).cast()),
                        p2u((&mut an as *mut bool).cast()),
                    ],
                )? == 0
                {
                    a.u[0] = 0;
                } else {
                    *a = SiftApArgs {
                        u: [1, ad, u64::from(an), 0, 0, 0, 0, 0],
                        ..Default::default()
                    };
                }
                Ok(true)
            }
            2 => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = a.u[1];
                ap_op_raw(305, &mut ra)?;
                let [tfn_id, ffn, cfn, sfn, dfn, tty] =
                    [ra.u[0], ra.u[1], ra.u[2], ra.u[3], ra.u[4], ra.u[5]];
                let mut ti = SiftApArgs::default();
                ti.u[0] = 0;
                ti.u[1] = tty;
                ap_op(101, &mut ti)?;
                let (tl, bv) = (ti.i[0], ti.u[0] != 0);
                let is_vol = |oid: u64| -> Result<bool, SiftError> {
                    Ok(oid != 0 && (tfn(277, func_volatile as *mut c_void, &[oid])? as u8) == b'v')
                };
                let is_ps = |oid: u64| -> Result<bool, SiftError> {
                    Ok(oid == 0 || (tfn(277, func_parallel as *mut c_void, &[oid])? as u8) == b's')
                };
                let agg_oid = a.u[1];
                let vol = is_vol(tfn_id)? || is_vol(ffn)?;
                let par =
                    is_ps(agg_oid)? && is_ps(tfn_id)? && is_ps(cfn)? && is_ps(sfn)? && is_ps(dfn)?;
                let pgcat = tfn(60, get_func_namespace as *mut c_void, &[agg_oid])? == 11;
                let osa = !a.p[0].is_null()
                    && tfn(0, sift_agg_osa_shippable as *mut c_void, &[p2u(a.p[0])])? != 0;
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
                    u2p(tfn(67, get_func_name as *mut c_void, &[agg_oid])?)
                } else {
                    ptr::null_mut()
                };
                Ok(true)
            }
            8 => {
                let rel = a.p[0];
                let [tbl, rid, ix, ops, np, ic] = fd_batch(
                    rel,
                    [
                        FD_SIFTAGGREL_TABLE,
                        FD_SIFTAGGREL_RELOID,
                        FD_SIFTAGGREL_INDEX,
                        FD_SIFTAGGREL_OPS,
                        FD_SIFTAGGREL_NUMERIC_PATHS,
                        FD_SIFTAGGREL_INT_CASTS,
                    ],
                );
                let jb = if ops != 0 {
                    fd_get(u2p(ops), FD_SIFTSTOREOPS_JSONB)
                } else {
                    0
                };
                let leaf: i64 = if jb == 0 {
                    -1
                } else if a.u[1] != 0 {
                    let ml = fd_get(u2p(jb), FD_SIFTJSONBOPS_MEMBER_LEAF);
                    if ml != 0 {
                        tfn(235, u2p(ml), &[rid, a.i[0] as u64, p2u(a.p[1])])? as i64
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
                    tfn(
                        236,
                        u2p(kl),
                        &[oid, u64::from(tbl != 0), a.i[0] as u64, p2u(a.p[1])],
                    )? as i64
                };
                let d = if leaf >= 0 {
                    let lvs = u2p(tfn(21, sift_agg_rel_leaves as *mut c_void, &[p2u(rel)])?);
                    u2p(fd_get(lvs, FD_SIFTCOLSCHEMA_COLS)
                        + (leaf as u64) * struct_size(SZ_SIFTCOLDEF))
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
                    let [pa, k, st, ty, fl, ln, pth] = fd_batch(
                        d,
                        [
                            FD_SIFTCOLDEF_PARENT,
                            FD_SIFTCOLDEF_KIND,
                            FD_SIFTCOLDEF_STORE,
                            FD_SIFTCOLDEF_TYPE,
                            FD_SIFTCOLDEF_FLAGS,
                            FD_SIFTCOLDEF_LANE,
                            FD_SIFTCOLDEF_PATH,
                        ],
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
                *a = SiftApArgs {
                    u: [
                        (leaf as u32 as u64) | (u64::from(dpar) << 32),
                        b,
                        dpack,
                        0,
                        0,
                        0,
                        0,
                        0,
                    ],
                    ..Default::default()
                };
                Ok(true)
            }
            9 => {
                let q = a.p[0];
                let kind = list_q(2, q, 0, ptr::null_mut(), 0) as i64;
                let att = list_q(2, q, 1, ptr::null_mut(), 0) as i64;
                let ops = u2p(tfn(
                    27,
                    sift_store_ops_require as *mut c_void,
                    &[a.u[1], u64::from(a.u[2] != 0)],
                )?);
                let jb = u2p(fd_get(ops, FD_SIFTSTOREOPS_JSONB));
                let kl = u2p(fd_get(jb, FD_SIFTJSONBOPS_KEY_LEAF));
                let key = if kind == 3 {
                    ptr::null_mut()
                } else {
                    u2p(fd_get(
                        u2p(list_q(1, q, 2, ptr::null_mut(), 0)),
                        FD_STRING_SVAL,
                    ))
                };
                let leaf: i64 = if !key.is_null() {
                    let dup = mem_op(4, key, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                    let mut ms = SiftApArgs::default();
                    ms.u[0] = 12;
                    ms.p[0] = dup;
                    let snode = make_node_op(&mut ms)?;
                    let l1 = list_op(5, snode, ptr::null_mut(), 0, 0)?.p[0];
                    tfn(
                        236,
                        kl,
                        &[a.u[1], u64::from(a.u[2] != 0), att as u64, p2u(l1)],
                    )? as i64
                } else {
                    list_q(2, q, 2, ptr::null_mut(), 0) as i64
                };
                let nk_ptr = a.p[2].cast::<c_int>();
                let idx = unsafe {
                    let cur = *nk_ptr;
                    *nk_ptr = cur + 1;
                    cur as u64
                };
                let sk = u2p(p2u(a.p[1]) + idx * struct_size(SZ_SCANKEYDATA));
                unsafe {
                    ptr::write_bytes(sk.cast::<u8>(), 0, struct_size(SZ_SCANKEYDATA) as usize)
                };
                let (strat, arg) = if key.is_null() {
                    let st = list_q(2, q, 3, ptr::null_mut(), 0);
                    let nn = list_q(2, q, 4, ptr::null_mut(), 0) as u32 as u64;
                    (33u64, ((leaf as u64) << 36) | ((st & 0xF) << 32) | nn)
                } else if kind == 1 {
                    (30u64, cstr_to_text(key)?)
                } else {
                    let mask = list_q(2, q, 3, ptr::null_mut(), 0) as u32 as u64;
                    (32u64, ((leaf as u64) << 16) | mask)
                };
                fd_set_batch(
                    sk,
                    [
                        (FD_SCANKEYDATA_SK_ATTNO, att as u64),
                        (FD_SCANKEYDATA_SK_STRATEGY, strat),
                        (FD_SCANKEYDATA_SK_ARGUMENT, arg),
                        (FD_SCANKEYDATA_SK_ARGUMENT, arg),
                    ],
                );
                Ok(true)
            }
            10 if a.i[0] == 6 || a.i[0] == 7 => {
                // AggPlan.dim_pexpr[SIFT_STAR_MAX_DIMS][SIFT_STAR_MAX_KEYS] (SIFT_STAR_MAX_KEYS == 8)
                let idx = a.u[1] * 8 + a.u[2];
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
                tfn(
                    237,
                    sift_agg_vec_type as *mut c_void,
                    &[a.u[1], a.u[2], p2u(col.as_mut_ptr().cast())],
                )?;
                a.i[0] = fd_get(col.as_ptr().cast(), FD_SIFTAGGINCOL_SCALE) as i64;
                Ok(true)
            }
            11 if a.i[0] == 3 => {
                let cr = a.p[1];
                if a.i[1] == 3 {
                    let opc = tfn(278, GetDefaultOpClass as *mut c_void, &[23, 403])?;
                    let fam = tfn(60, get_opclass_family as *mut c_void, &[opc])?;
                    let mut oa = SiftApArgs::default();
                    oa.u[0] = 8;
                    oa.u[1] = a.u[1];
                    oa.u[2] = fam;
                    ap_op(102, &mut oa)?;
                    a.u[0] = oa.u[0];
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
                        && tfn(
                            262,
                            sift_store_table_col_exact as *mut c_void,
                            &[p2u(a.p[0]), att as u64],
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
        },
        306 => match (a.u[0], a.u[1]) {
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
                v[0] = tfn(
                    26,
                    cstring_to_text_with_len as *mut c_void,
                    &[p2u(a.p[2]), a.u[3]],
                )?;
                v[1] = u64::from(a.u[2] != 0);
                if !a.p[3].is_null() {
                    v[2] = cstr_to_text(a.p[3])?;
                }
                if !a.p[4].is_null() {
                    v[3] = tfn(
                        26,
                        cstring_to_text_with_len as *mut c_void,
                        &[p2u(a.p[4]), a.u[4]],
                    )?;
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
                tfn(
                    34,
                    tuplestore_putvalues as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        p2u(a.p[1]),
                        p2u(v.as_ptr().cast()),
                        p2u(n.as_ptr().cast()),
                    ],
                )?;
                Ok(true)
            }
            (1, 3) => {
                let rsi = u2p(fd_get(a.p[0], FD_FUNCTIONCALLINFOBASEDATA_RESULTINFO));
                tfn(40, InitMaterializedSRF as *mut c_void, &[p2u(a.p[0]), 0])?;
                let [sr, sd] =
                    fd_batch(rsi, [FD_RETURNSETINFO_SETRESULT, FD_RETURNSETINFO_SETDESC]);
                let tys: [u32; 4] = [25, 25, 25, 25];
                tfn(
                    279,
                    sift_api_check_desc as *mut c_void,
                    &[sd, p2u(tys.as_ptr().cast()), 3, 4],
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
                tfn(
                    34,
                    tuplestore_putvalues as *mut c_void,
                    &[
                        p2u(a.p[0]),
                        p2u(a.p[1]),
                        p2u(v.as_ptr().cast()),
                        p2u(n.as_ptr().cast()),
                    ],
                )?;
                Ok(true)
            }
            (1, 8) => {
                let r = mem_op(8, a.p[0], ptr::null_mut(), ptr::null_mut(), 16, 0, 0)?;
                let own = u2p(tfn(
                    25,
                    sift_rs_own as *mut c_void,
                    &[p2u(a.p[0]), p2u(a.p[1]), p2u(a.p[2])],
                )?);
                // SiftFilterReg layout: { SiftRsOwned *own; SiftRsFilterReg *rs; }
                unsafe {
                    *r.cast::<*mut c_void>() = own;
                    *r.cast::<*mut c_void>().add(1) = a.p[1];
                }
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
                ap_op_raw(306, &mut ra)?;
                let slots = ra.p[0].cast::<SpecsMemoSlot>();
                let target = unsafe { CStr::from_ptr(a.p[0].cast()) }.to_bytes();
                for i in 0..8 {
                    let s = unsafe { &mut *slots.add(i) };
                    if !s.cx.is_null()
                        && s.index == a.u[2] as u32
                        && unsafe { CStr::from_ptr(s.text.cast()) }.to_bytes() == target
                    {
                        s.used = tfn(127, sift_cache_tick as *mut c_void, &[])?;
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
                ap_op_raw(306, &mut ra)?;
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                a.p[0] = u2p(tfn(
                    22,
                    sift_cache_create_context_in as *mut c_void,
                    &[p2u(g0.p[0]), p2u(c"sift cache scope specs".as_ptr().cast())],
                )?);
                Ok(true)
            }
            (2, 4) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 97;
                ap_op_raw(306, &mut ra)?;
                let slot = ra.u[0] as usize;
                let s = unsafe { &mut *ra.p[0].cast::<SpecsMemoSlot>().add(slot) };
                if memo_publish((s as *mut SpecsMemoSlot).cast(), a.p[0])? {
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
                ap_op_raw(306, &mut ra)?;
                let g = ra.u[0];
                let slots = ra.p[0].cast::<LegsMemoSlot>();
                for i in 0..4 {
                    let s = unsafe { &mut *slots.add(i) };
                    if !s.cx.is_null()
                        && s.gen_id == g
                        && s.index == a.u[2] as u32
                        && s.scope == a.i[0] as c_int
                    {
                        s.used = tfn(127, sift_cache_tick as *mut c_void, &[])?;
                        unsafe {
                            ptr::copy_nonoverlapping(
                                s.legs.as_ptr(),
                                a.p[0].cast::<SiftScopeLeg>(),
                                2,
                            )
                        };
                        *a = SiftApArgs {
                            u: [1, g, 0, 0, 0, 0, 0, 0],
                            i: [i64::from(s.n), 0, 0, 0],
                            ..Default::default()
                        };
                        return Ok(true);
                    }
                }
                *a = SiftApArgs {
                    u: [0, g, 0, 0, 0, 0, 0, 0],
                    ..Default::default()
                };
                Ok(true)
            }
            (2, 6) => {
                unsafe {
                    ptr::write_bytes(
                        a.p[1].cast::<u8>(),
                        0,
                        2 * core::mem::size_of::<SiftScopeLeg>(),
                    )
                };
                let n = tfn(
                    271,
                    sift_scope_legs_find as *mut c_void,
                    &[p2u(a.p[0]), a.i[0] as u64, p2u(a.p[1])],
                )? as i64;
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 95;
                ra.u[2] = a.u[2];
                ap_op_raw(306, &mut ra)?;
                *a = SiftApArgs {
                    u: [ra.u[0], 0, 0, 0, 0, 0, 0, 0],
                    i: [n, 0, 0, 0],
                    ..Default::default()
                };
                Ok(true)
            }
            (2, 7) => {
                let mut ra = SiftApArgs::default();
                ra.u[0] = 2;
                ra.u[1] = 94;
                ap_op_raw(306, &mut ra)?;
                let slot = ra.u[0] as usize;
                let s = unsafe { &mut *ra.p[0].cast::<LegsMemoSlot>().add(slot) };
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                let cx = u2p(tfn(
                    22,
                    sift_cache_create_context_in as *mut c_void,
                    &[p2u(g0.p[0]), p2u(c"sift cache scope legs".as_ptr().cast())],
                )?);
                let old = mem_op(6, cx, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                let mut cp = [unsafe { *a.p[0].cast::<SiftScopeLeg>() }, unsafe {
                    *a.p[0].cast::<SiftScopeLeg>().add(1)
                }];
                for leg in cp.iter_mut().take(a.i[1] as usize) {
                    leg.pred =
                        ast_op(20, leg.pred, ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0)?.p[0];
                    leg.via_pred = ast_op(
                        20,
                        leg.via_pred,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        0,
                        0,
                        0,
                        0,
                    )?
                    .p[0];
                }
                let _ = mem_op(6, old, ptr::null_mut(), ptr::null_mut(), 0, 0, 0)?;
                if memo_publish((s as *mut LegsMemoSlot).cast(), cx)? {
                    s.index = a.u[2] as u32;
                    s.scope = a.i[0] as c_int;
                    s.gen_id = a.u[3];
                    s.n = a.i[1] as c_int;
                    s.legs = cp;
                } else {
                    unsafe { ptr::write_bytes(s.legs.as_mut_ptr(), 0, 2) };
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
                    tfn(
                        263,
                        hash_search as *mut c_void,
                        &[ctes, p2u((&k as *const CteKey).cast()), 0, 0],
                    )? != 0,
                );
                Ok(true)
            }
            (4, 2) => {
                let q = a.p[0];
                let (np, nv) = (a.u[2] as usize, a.u[3] as usize);
                unsafe {
                    ptr::write_bytes(q.cast::<u8>(), 0, struct_size(SZ_SIFTAGGCARDQUERY) as usize)
                };
                let preds = fd_addr(q, FD_SIFTAGGCARDQUERY_PREDS);
                let eq = fd_addr(q, FD_SIFTAGGCARDQUERY_EQ);
                let vals = if nv > 0 {
                    let b = mem_op(
                        0,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        (nv * 8) as u64,
                        0,
                        0,
                    )?;
                    unsafe {
                        ptr::copy_nonoverlapping(a.p[2].cast::<u8>(), b.cast::<u8>(), nv * 8)
                    };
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
                    let dst = unsafe { preds.cast::<u8>().add(i * psz) };
                    let src = unsafe { a.p[1].cast::<u8>().add(i * psz) };
                    unsafe { ptr::copy_nonoverlapping(src, dst, psz) };
                    let eq_i = unsafe { *a.p[4].cast::<u64>().add(i) };
                    arr_rw(eq, 8, i as u64, true, eq_i);
                    let [off, cnt] = unsafe { *offs.add(i) };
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
                let mut g3 = SiftApArgs::default();
                g3.u[0] = 3;
                ap_q(10, &mut g3);
                let dsz = ((g3.u[6] >> 32) & 0xFFFF) as usize;
                let deriv = unsafe {
                    fd_addr(a.p[1], FD_SIFTAGGSPEC_DERIVE)
                        .cast::<u8>()
                        .add(a.i[0] as usize * dsz)
                };
                let mut item = [0u64; 1024];
                tfn(
                    33,
                    sift_agg_pgexpr_item as *mut c_void,
                    &[
                        p2u(a.p[1]),
                        p2u(deriv.cast()),
                        p2u(item.as_mut_ptr().cast()),
                    ],
                )?;
                let hdr = unsafe { &*item.as_ptr().cast::<SiftAggPgItemHdr>() };
                let mut qc = SiftApArgs::default();
                qc.u[0] = 4;
                qc.p[0] = a.p[0];
                qc.p[1] = hdr.expr;
                qc.i[0] = 1;
                ap_op(105, &mut qc)?;
                let mut rd = a.p[2];
                let mut g2 = SiftApArgs::default();
                g2.u[0] = 2;
                ap_q(10, &mut g2);
                let fliha = (g2.u[7] >> 32) as i32 as i64;
                let col_sz = struct_size(SZ_SIFTAGGCOL) as usize;
                let cols_base = unsafe {
                    item.as_ptr()
                        .cast::<u8>()
                        .add(core::mem::size_of::<SiftAggPgItemHdr>())
                };
                for j in 0..hdr.nin as usize {
                    let c = unsafe { cols_base.add(j * col_sz) }.cast::<c_void>();
                    let [src, att] = fd_batch(c, [FD_SIFTAGGCOL_SRC, FD_SIFTAGGCOL_ATTNO]);
                    if src == 0 && (att as i64) > 0 {
                        rd = bms_op(1, rd, ptr::null_mut(), (att as i64) - fliha, 0)?;
                    }
                }
                let mut g0 = SiftApArgs::default();
                ap_q(10, &mut g0);
                *a = SiftApArgs {
                    p: [
                        rd,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ],
                    d: [
                        qc.d[1] + f64::from(hdr.nin) * g0.d[0],
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                        0.0,
                    ],
                    ..Default::default()
                };
                Ok(true)
            }
            _ => Ok(false),
        },
        _ => Ok(false),
    }
}
