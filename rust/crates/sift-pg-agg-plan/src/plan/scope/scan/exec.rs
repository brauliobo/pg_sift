use super::*;
use crate::plan::scope::pg as scope_pg;
/* ---- ScopeScanState CustomScan lifecycle ---- */
pub fn price_f64(prices: u64, idx: i32) -> Result<f64, SiftError> {
    let sp = scope_pg::node_fields(list_nth(prices, idx)?, 0, 30)?[0];
    let s = unsafe { crate::guard::cstr_or_empty(u2p::<c_char>(sp)) };
    Ok(s.parse::<f64>().unwrap_or(0.0))
}
#[inline]
pub fn spec_is_unnest(spec: *const CSiftAggSpec) -> Result<bool, SiftError> {
    if spec.is_null() {
        return Ok(false);
    }
    Ok(exec(2, p2u(spec), 8, 1, &[])?[0] != 0)
}
pub fn scan_source_unpack(
    src: &mut ScopeScanSource,
    ps: u64,
    scope: u64,
    scan: u64,
    prices: u64,
) -> Result<(), SiftError> {
    src.spec = u2p(cat(5, scope, 8, 3, &[])?[0]);
    let params = exec(2, ps, 7, 1, &[])?[0];
    src.scan_spec = u2p(cat(5, scan, 14, 4, &[params])?[0]);
    let _ = exec(4, p2u(src.scan_spec), 9, 0, &[ps])?;
    src.open = price_f64(prices, 0)?;
    src.body = price_f64(prices, 1)?;
    src.out = price_f64(prices, 2)?;
    src.parts = price_f64(prices, 5)?;
    src.part_cost = price_f64(prices, 6)?;
    let sp = unsafe { &*src.spec };
    src.ops = cat(5, u64::from(sp.relid), 15, 4, &[u64::from(sp.is_table)])?[0];
    Ok(())
}
pub fn scan_source_begin(
    src: &mut ScopeScanSource,
    ps: u64,
    scope: u64,
    scan: u64,
    prices: u64,
) -> Result<(), SiftError> {
    unsafe {
        scan_source_unpack(src, ps, scope, scan, prices)?;
        let sp = &*src.spec;
        src.rel = cat(3, u64::from(sp.relid), 5, 0, &[u64::from(sp.is_table)])?[0];
        if sp.is_table {
            src.heap = src.rel;
            let qcx = exec(2, ps, 0, 1, &[])?[2];
            let ss = &*src.scan_spec;
            let iqual = exec(2, p2u(src.scan_spec), 9, 1, &[1])?[0];
            src.table_quals = exec(5, src.ops, 14, 1, &[src.rel, iqual, p2u(ss.jsonqual), qcx])?[0];
        } else {
            let indrelid = cat(3, src.rel, 5, 2, &[1])?[3];
            src.heap = cat(3, indrelid, 0, 0, &[PG_LOCK_ACCESS_SHARE])?[0];
            let _ = exec(
                4,
                ps,
                11,
                0,
                &[
                    p2u(src.scan_spec),
                    src.rel,
                    p2u(&mut src.keys),
                    p2u(&mut src.nkeys),
                    p2u(&mut src.rtkeys),
                    p2u(&mut src.nrt),
                ],
            )?;
        }
        Ok(())
    }
}
pub fn scan_begin(node: u64, estate: u64, eflags: i32) -> Result<(), SiftError> {
    unsafe {
        let ps0 = exec(2, node, 0, 1, &[])?;
        let cs = ps0[3];
        let priv_l = scope_pg::plan_fields(cs, 0, 6)?[3];
        let scopes = list_nth(priv_l, 0)?;
        let scans = list_nth(priv_l, 1)?;
        let prices = list_nth(priv_l, 2)?;
        let first_price = list_nth(prices, 0)?;
        let kept = p2u(sift_agg_scope_parts_kept(u2p(cs), u2p(node), eflags));
        let nkept = bms_count(kept)?.max(1) as usize;
        let mut rt = Box::new(ScopeScanRt {
            sources: vec![ScopeScanSource::default(); nkept],
            nsources: 0,
            key: 0,
            key_type: 0,
            started: false,
            serial_why: ptr::null(),
            par_workers: 0,
            workers: 0,
            serial_because: ptr::null(),
            gcx: 0,
            group: 0,
            groups: ptr::null_mut(),
            scope_keys: ptr::null_mut(),
            key_at: 0,
            stats: MaybeUninit::zeroed().assume_init(),
            members: 0,
            nscope_keys: 0,
            join: price_f64(first_price, 4)?,
            pairs: price_f64(first_price, 3)?,
            fallback: ptr::null(),
        });
        let psafe = scope_pg::node_fields(list_nth(first_price, 7)?, 1, 30)?[0] != 0;
        let pw_plan = if list_len(first_price)? > 8 {
            scope_pg::node_fields(list_nth(first_price, 8)?, 1, 30)?[0] as i32
        } else {
            0
        };
        let (sc_code, pw) = scan_begin_parallel_cfg(list_len(scopes)?, psafe, pw_plan);
        rt.par_workers = pw;
        rt.serial_why = match sc_code as u8 {
        1 => c"a scope scan of more than one partition runs in one process".as_ptr(),
        2 => c"PostgreSQL plans no workers for the statement or its table, or an expression it computes is not parallel safe".as_ptr(),
        _ => ptr::null(),
    };
        for i in 0..list_len(scopes)? {
            if bms_is_member(i, kept)? {
                let idx = rt.nsources;
                rt.nsources += 1;
                scan_source_begin(
                    &mut rt.sources[idx],
                    node,
                    list_nth(scopes, i)?,
                    list_nth(scans, i)?,
                    list_nth(prices, i)?,
                )?;
            }
        }
        if rt.nsources == 0 {
            scan_source_unpack(
                &mut rt.sources[0],
                node,
                list_nth(scopes, 0)?,
                list_nth(scans, 0)?,
                first_price,
            )?;
        }
        let cplans = scope_pg::plan_fields(cs, 0, 7)?[0];
        let mut cps = 0u64;
        for i in 0..list_len(cplans)? {
            let ch = exec(
                2,
                list_nth(cplans, i)?,
                estate,
                0,
                &[eflags as u64, 0, 0, 0, 0, 0, 0, 0],
            )?[0];
            cps = lappend(cps, ch)?;
        }
        let _ = exec(2, node, 2, 1, &[cps, 0])?;
        let cexpr0 = list_nth(scope_pg::plan_fields(cs, 0, 7)?[1], 0)?;
        rt.key = exec(2, cexpr0, node, 0, &[0, 0, 0, 0, 0, 0, 0, 4])?[0];
        let kty = expr_type_mod_coll(cexpr0)?.0;
        rt.key_type = if (*rt.sources[0].spec).key_array {
            scope_pg::expression(u64::from(kty), 0, 21)?[0] as u32
        } else {
            kty
        };
        let raw = Box::into_raw(rt);
        let _ = exec(
            1,
            ps0[2],
            8,
            1,
            &[p2u(raw), drop_scope_scan_rt as *const () as usize as u64],
        )?;
        let _ = exec(2, node, 5, 1, &[1, p2u(raw)])?;
        Ok(())
    }
}
pub fn run_keys(st: &ScopeScanRt, econtext: u64) -> Result<(Vec<u64>, i32), SiftError> {
    unsafe {
        let ev = exec(2, st.key, econtext, 0, &[0, 0, 0, 0, 0, 0, 0, 6])?;
        if ev[1] != 0 {
            return Ok((Vec::new(), 0));
        }
        if !((*st.sources[0].spec).key_array) {
            return Ok((vec![ev[0]], 1));
        }
        let tyi = cat(3, u64::from(st.key_type), 1, 1, &[])?;
        let dec = cat(
            4,
            ev[0],
            2,
            3,
            &[u64::from(st.key_type), tyi[0], tyi[1], tyi[2]],
        )?;
        let m = dec[1] as usize;
        let els = crate::guard::opt_slice(u2p::<u64>(dec[2]), m);
        let nls = crate::guard::opt_slice(u2p::<bool>(dec[3]), m);
        let mut vals: Vec<u64> = Vec::with_capacity(m);
        for i in 0..m {
            if !nls[i] {
                vals.push(els[i]);
            }
        }
        let cmp_finfo = cat(3, u64::from(st.key_type), 13, 1, &[0x40])?[2];
        let mut err_slot: Option<SiftError> = None;
        sift_host::sort::sort_by(&mut vals[..], &mut |&a, &b| {
            if err_slot.is_some() {
                return core::cmp::Ordering::Equal;
            }
            match scope_cmp(cmp_finfo, a, b) {
                Ok(c) => c.cmp(&0),
                Err(e) => {
                    err_slot = Some(e);
                    core::cmp::Ordering::Equal
                }
            }
        });
        if let Some(e) = err_slot {
            return Err(e);
        }
        let mut u = Vec::with_capacity(vals.len());
        for v in vals {
            if let Some(&prev) = u.last()
                && scope_cmp(cmp_finfo, prev, v)? == 0
            {
                continue;
            }
            u.push(v);
        }
        let n = u.len() as i32;
        Ok((u, n))
    }
}
pub fn member_ndv(src: &ScopeScanSource, hatt: i16) -> Result<f64, SiftError> {
    let sp = unsafe { &*src.spec };
    let vr = cat(5, u64::from(sp.relid), 0, 2, &[sp.member_col as u64, 1])?;
    let ndv = f64::from_bits(vr[3]);
    if vr[0] != 0 && ndv > 0.0 {
        return Ok(ndv);
    }
    let h_oid = cat(3, src.heap, 12, 1, &[])?[0];
    let st = cat(3, h_oid, 3, 3, &[hatt as u64, src.heap])?;
    if st[0] != 0 {
        let d = f64::from_bits(st[1]);
        let rows = if vr[0] != 0 && vr[2] > 0 {
            vr[2] as f64
        } else {
            f64::from_bits(st[2])
        };
        return Ok(if d < 0.0 { -d * rows.max(1.0) } else { d });
    }
    Ok(0.0)
}
pub fn array_bytes(src: &ScopeScanSource) -> Result<usize, SiftError> {
    let sp = unsafe { &*src.spec };
    Ok(cat(
        4,
        src.rel,
        4,
        3,
        &[
            p2u(src.members.member),
            u64::from(src.members.n),
            sp.member_col as u64,
        ],
    )?[0] as usize)
}
pub fn use_hash_filter(src: &ScopeScanSource) -> Result<bool, SiftError> {
    let sp = unsafe { &*src.spec };
    let unnest = spec_is_unnest(src.scan_spec)?;
    let max_bytes = exec(1, 0, 2, 0, &[])?[2] as usize;
    let ab = if !src.members.member.is_null() {
        array_bytes(src)?
    } else {
        0
    };
    Ok(scan_use_hash_filter(
        sp.is_table,
        unnest,
        !src.members.member.is_null(),
        ab,
        max_bytes,
    ))
}
pub fn weight_capacity(src: &ScopeScanSource) -> Result<u64, SiftError> {
    let sp = unsafe { &*src.spec };
    let unnest = spec_is_unnest(src.scan_spec)?;
    Ok(scan_weight_cap(
        src.members.n,
        sp.is_table,
        unnest,
        sp.once,
        use_hash_filter(src)?,
        src.pairs,
    ))
}
pub fn source_scan_price_calc(
    st: &ScopeScanRt,
    src: &ScopeScanSource,
    with_out: bool,
) -> Result<f64, SiftError> {
    unsafe {
        let sp = &*src.spec;
        let (mut kept, mut total, mut rparts, mut ndv) = (0i64, 0i64, 0.0f64, 0.0f64);
        if src.router != 0 {
            let rc = exec(5, src.ops, 3, 0, &[src.router])?;
            kept = rc[0] as i64;
            total = rc[1] as i64;
            rparts = f64::from_bits(rc[2]);
            if total > 0 && !sp.is_table {
                let lead = exec(5, src.ops, 12, 1, &[u64::from(sp.relid), 0])?[0] as i64 as i32;
                if lead == sp.member_col {
                    let ik = cat(3, src.rel, 4, 2, &[])?[3];
                    let hatt = *u2p::<i16>(ik).add((sp.member_col - 1) as usize);
                    ndv = member_ndv(src, hatt)?;
                }
            }
        }
        let guc = guc_snapshot()?.0;
        let (_, _, _, _, _, par_setup) = cost_snapshot()?;
        Ok(source_scan_price(
            src.members.n,
            src.router != 0,
            kept,
            total,
            rparts,
            src.parts,
            ndv,
            src.open,
            src.body,
            src.part_cost,
            src.out,
            with_out,
            st.par_workers,
            sp.is_table,
            (guc & 32) != 0,
            (guc & 64) != 0,
            par_setup,
        ))
    }
}
pub fn member_bytes(src: &ScopeScanSource) -> Result<usize, SiftError> {
    let sp = unsafe { &*src.spec };
    let pairs =
        src.members.n as usize * (core::mem::size_of::<u64>() + core::mem::size_of::<u32>());
    if src.members.n > 0 && src.members.member.is_null() {
        return Ok(pairs);
    }
    let att = cat(3, src.rel, 5, 2, &[sp.member_col as u64])?;
    let byval = (att[2] & 1) != 0;
    let ab = if byval { 0 } else { array_bytes(src)? };
    Ok(
        pairs
            + ab
            + weight_capacity(src)? as usize * core::mem::size_of::<CSiftScopeMemberWeight>(),
    )
}
pub fn scan_members(st: &mut ScopeScanRt, si: usize, snap: u64) -> Result<(), SiftError> {
    unsafe {
        let src = st.sources[si];
        let sp = &*src.spec;
        let att = cat(3, src.rel, 5, 2, &[sp.member_col as u64])?;
        let typid = att[0] as u32;
        let attlen = att[1] as i64 as i16;
        let byval = (att[2] & 1) != 0;
        let align = (att[2] >> 8) as u8;
        let scale = if scope_pg::expression(u64::from(typid), 0, 61)?[0] == 0 {
            SIFT_AGG_SCALE_DATUM
        } else {
            0
        };
        let mut weights = CSiftScopeWeights {
            col: plain_agg_col(sp.member_col, typid, scale),
            cmp: ptr::null_mut(),
            hash: ptr::null_mut(),
            entries: ptr::null_mut(),
            mask: 0,
            typlen: attlen,
            byval,
            sorted: ptr::null(),
            nsorted: 0,
        };
        let mut spec_ptr = src.scan_spec;
        let cap = weight_capacity(&src)?;
        let unnest = spec_is_unnest(src.scan_spec)?;
        if cap > 0 {
            if !byval {
                let tc = cat(3, u64::from(typid), 13, 1, &[0xC0])?;
                weights.cmp = u2p(tc[2]);
                weights.hash = u2p(tc[3]);
            }
            let cur_cx = exec(1, 0, 0, 1, &[])?[0];
            let bytes = cap as usize * core::mem::size_of::<CSiftScopeMemberWeight>();
            weights.entries = u2p(exec(1, cur_cx, 7, 1, &[bytes as u64])?[0]);
            weights.mask = (cap - 1) as u32;
            for i in 0..src.members.n as usize {
                let mv = (*src.members.member.add(i)) as u64;
                let cnt = if sp.once || src.members.nkeys.is_null() {
                    1
                } else {
                    *src.members.nkeys.add(i)
                };
                let slot = weight_entry(&weights, mv)?;
                *slot = CSiftScopeMemberWeight {
                    member: mv,
                    count: cnt,
                    _pad: 0,
                };
            }
            let new_sp = pg_alloc_typed::<CSiftAggSpec>(1, false)?;
            ptr::copy_nonoverlapping(src.scan_spec, new_sp, 1);
            let _ = exec(2, p2u(new_sp), 9, 1, &[2, p2u(&weights)])?;
            spec_ptr = new_sp;
        }
        if sp.is_table {
            if unnest {
                let _ = exec(
                    5,
                    src.ops,
                    17,
                    1,
                    &[
                        p2u(spec_ptr),
                        st.group,
                        src.rel,
                        snap,
                        src.router,
                        p2u(&mut st.stats),
                    ],
                )?;
            } else {
                let _ = exec(
                    5,
                    src.ops,
                    16,
                    1,
                    &[
                        p2u(spec_ptr),
                        st.group,
                        src.rel,
                        src.table_quals,
                        snap,
                        p2u(&mut st.stats),
                    ],
                )?;
            }
            return Ok(());
        }
        let members_arr = if use_hash_filter(&src)? {
            0
        } else {
            cat(
                4,
                p2u(src.members.member),
                3,
                3,
                &[
                    u64::from(typid),
                    i64::from(attlen) as u64,
                    u64::from(byval),
                    u64::from(align),
                    u64::from(src.members.n),
                ],
            )?[0]
        };
        let (_, _, max_pw, _) = guc_snapshot()?;
        st.serial_because = if max_pw > 0 {
            st.serial_why
        } else {
            ptr::null()
        };
        let r = exec(
            4,
            p2u(spec_ptr),
            src.heap,
            2,
            &[
                src.rel,
                src.ops,
                members_arr,
                src.router,
                src.nkeys as u64,
                p2u(src.keys),
                p2u(src.rtkeys),
                src.nrt as u64,
                sp.member_col as u64,
                st.group,
                snap,
                p2u(st.serial_because),
                u64::from(unnest),
                p2u(&mut st.stats),
                u64::from(!st.serial_why.is_null()),
            ],
        )?;
        if !unnest {
            st.workers = r[0] as i32;
            st.serial_because = u2p(r[1]);
        }
        Ok(())
    }
}
pub fn scan_run_groups(
    st: &mut ScopeScanRt,
    snap: u64,
    qcx: u64,
    keys_in: &[u64],
    by_key: bool,
    desc: u64,
) -> Result<(), SiftError> {
    unsafe {
        let n = keys_in.len() as i32;
        let ng = if by_key { keys_in.len() } else { 1 };
        let ns = st.nsources;
        let mut km = vec![EMPTY_MEMBERS; ng * ns];
        let mut kr = vec![0u64; ng * ns];
        let mut cells = vec![
            ScanGroupCell {
                pairs: 0,
                bytes: 0,
                price: 0.0,
                members_n: 0,
                over_mem: false,
            };
            ng * ns
        ];
        let keys_ptr = if by_key {
            let kb = exec(1, st.gcx, 4, 1, &[(keys_in.len().max(1) * 8) as u64])?[0];
            crate::guard::opt_slice_mut(u2p::<u64>(kb), keys_in.len()).copy_from_slice(keys_in);
            st.scope_keys = u2p(kb);
            st.groups = u2p(exec(1, st.gcx, 5, 1, &[(keys_in.len().max(1) * 8) as u64])?[0]);
            kb
        } else {
            p2u(keys_in.as_ptr())
        };
        for i in 0..ns {
            let src = st.sources[i];
            let sp = &*src.spec;
            let mty = cat(3, src.rel, 5, 2, &[sp.member_col as u64])?[0];
            if n > 0 {
                let _ = exec(
                    5,
                    src.ops,
                    18,
                    1,
                    &[
                        src.heap,
                        src.rel,
                        sp.ord as u64,
                        snap,
                        u64::from(st.key_type),
                        keys_ptr,
                        n as u64,
                        mty,
                        p2u(src.keys),
                        src.nkeys as u64,
                        st.gcx,
                        u64::from(by_key),
                        p2u(km.as_mut_ptr().add(i * ng)),
                        p2u(kr.as_mut_ptr().add(i * ng)),
                    ],
                )?;
            }
            for g in 0..ng {
                let idx = i * ng + g;
                st.sources[i].members = km[idx];
                st.sources[i].router = kr[idx];
                let _ = exec(4, 0, 12, 0, &[])?;
                let nk_sl = if km[idx].nkeys.is_null() {
                    None
                } else {
                    Some(crate::guard::opt_slice(km[idx].nkeys, km[idx].n as usize))
                };
                st.sources[i].pairs = member_pairs_count(km[idx].n, nk_sl);
                cells[idx] = ScanGroupCell {
                    pairs: st.sources[i].pairs,
                    bytes: member_bytes(&st.sources[i])?,
                    price: source_scan_price_calc(st, &st.sources[i], !by_key)?,
                    members_n: km[idx].n,
                    over_mem: km[idx].n > 0 && km[idx].member.is_null(),
                };
            }
        }
        let work_mem_bytes = guc_snapshot()?.1.max(0) as usize * 1024;
        let (total_m, verdict) = eval_scan_groups(
            by_key,
            n,
            SCOPE_TOPK_MAX_KEYS,
            work_mem_bytes,
            st.join,
            st.pairs,
            st.sources[0].out,
            &cells,
        );
        st.members = total_m;
        if verdict == ScanRunVerdict::ExceedsWorkMem {
            st.fallback = c"the members of the scope keys exceed work_mem".as_ptr();
        } else if verdict == ScanRunVerdict::JoinCheaper {
            st.fallback = cstr_to_pg(&format!(
                "join is cheaper for {n} key{}",
                if n == 1 { "" } else { "s" }
            ))?;
        } else {
            for g in 0..ng {
                st.group = exec(4, p2u(st.sources[0].scan_spec), 0, 0, &[st.gcx, desc])?[0];
                if by_key {
                    *st.groups.add(g) = st.group;
                }
                for i in 0..ns {
                    let idx = i * ng + g;
                    st.sources[i].members = km[idx];
                    st.sources[i].router = kr[idx];
                    st.sources[i].pairs = cells[idx].pairs;
                    if st.sources[i].members.n > 0 {
                        scan_members(st, i, snap)?;
                    }
                }
                let _ = exec(1, qcx, 1, 1, &[])?;
                let _ = exec(4, st.group, 1, 0, &[])?;
                let _ = exec(1, st.gcx, 1, 1, &[])?;
            }
        }
        Ok(())
    }
}
pub fn scan_run(node: u64, st: &mut ScopeScanRt) -> Result<(), SiftError> {
    unsafe {
        let ps0 = exec(2, node, 0, 1, &[])?;
        let ps1 = exec(2, node, 1, 1, &[])?;
        let old = exec(1, ps0[2], 1, 1, &[])?[0];
        let desc = exec(2, ps1[0], 4, 1, &[0])?[0];
        let by_key = (*st.sources[0].spec).by_key;
        st.started = true;
        st.gcx = exec(1, ps0[2], 2, 1, &[p2u(c"sift agg scope groups".as_ptr())])?[0];
        let (keys, n) = run_keys(st, ps0[0])?;
        st.nscope_keys = i64::from(n);
        let _ = exec(1, st.gcx, 1, 1, &[])?;
        for i in 0..st.nsources {
            let src = st.sources[i];
            let is_tab = (*src.spec).is_table;
            let _ = cat(3, src.rel, 10, 0, &[u64::from(is_tab), ps0[1]])?;
            if is_tab {
                let _ = exec(5, src.ops, 15, 1, &[src.rel, src.table_quals, ps0[0]])?;
            } else if src.nrt > 0 {
                let _ = exec(
                    2,
                    ps0[0],
                    p2u(src.rtkeys),
                    0,
                    &[src.nrt as u64, 0, 0, 0, 0, 0, 0, 8],
                )?;
            }
        }
        if scan_run_verdict(
            by_key,
            n,
            SCOPE_TOPK_MAX_KEYS,
            false,
            0,
            1,
            0.0,
            1.0,
            0.0,
            0,
        ) == ScanRunVerdict::TooManyKeys
        {
            st.fallback = c"the statement names too many scope keys".as_ptr();
        } else if !by_key || n > 0 {
            scan_run_groups(st, ps0[1], ps0[2], &keys, by_key, desc)?;
        }
        let _ = exec(1, old, 1, 1, &[])?;
        Ok(())
    }
}
pub fn scan_next(node: u64, st: &mut ScopeScanRt) -> Result<u64, SiftError> {
    unsafe {
        let ps1 = exec(2, node, 1, 1, &[])?;
        let slot = ps1[0];
        let _ = exec(2, slot, 0, 2, &[])?;
        let _ = exec(1, ps1[3], 1, 1, &[])?;
        let sl = exec(2, slot, 3, 1, &[])?;
        if !((*st.sources[0].spec).by_key) {
            if exec(4, st.group, 3, 0, &[sl[2], sl[3]])?[0] != 0 {
                return Ok(exec(2, slot, 1, 2, &[])?[0]);
            }
            return Ok(0);
        }
        let natts = sl[1] as usize;
        while st.key_at < st.nscope_keys {
            let grp = *st.groups.add(st.key_at as usize);
            if grp == 0 {
                break;
            }
            if exec(4, grp, 3, 0, &[sl[2], sl[3]])?[0] != 0 {
                *u2p::<u64>(sl[2]).add(natts - 1) = *st.scope_keys.add(st.key_at as usize);
                *u2p::<bool>(sl[3]).add(natts - 1) = false;
                return Ok(exec(2, slot, 1, 2, &[])?[0]);
            }
            st.key_at += 1;
        }
        Ok(0)
    }
}
pub fn scan_reset(st: &mut ScopeScanRt) -> Result<(), SiftError> {
    unsafe {
        if !st.groups.is_null() {
            for &grp in sift_pg_base::guard::opt_slice(st.groups, st.nscope_keys.max(0) as usize) {
                if grp != 0 {
                    let _ = exec(4, grp, 2, 0, &[])?;
                }
            }
        } else if st.group != 0 {
            let _ = exec(4, st.group, 2, 0, &[])?;
        }
        st.group = 0;
        st.groups = ptr::null_mut();
        if st.gcx != 0 {
            let _ = exec(1, st.gcx, 3, 1, &[])?;
            st.gcx = 0;
        }
        st.scope_keys = ptr::null_mut();
        st.key_at = 0;
        st.stats = MaybeUninit::zeroed().assume_init();
        st.members = 0;
        st.nscope_keys = 0;
        st.workers = 0;
        st.serial_because = ptr::null();
        st.started = false;
        st.fallback = ptr::null();
        for i in 0..st.nsources {
            let _ = exec(4, p2u(st.sources[i].scan_spec), 10, 0, &[])?;
        }
        Ok(())
    }
}
pub fn scan_end(node: u64, st: &mut ScopeScanRt) -> Result<(), SiftError> {
    scan_reset(st)?;
    let cps = exec(2, node, 1, 1, &[])?[1];
    for i in 0..list_len(cps)? {
        let _ = exec(2, list_nth(cps, i)?, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 1])?;
    }
    for i in 0..st.nsources {
        let src = st.sources[i];
        let is_tab = unsafe { (*src.spec).is_table };
        if !is_tab {
            let _ = cat(3, src.heap, 6, 0, &[PG_LOCK_NO_LOCK])?;
        }
        let _ = cat(3, src.rel, 9, 0, &[u64::from(is_tab), PG_LOCK_NO_LOCK])?;
    }
    Ok(())
}
pub fn scan_explain(node: u64, st: &ScopeScanRt, ancestors: u64, es: u64) -> Result<(), SiftError> {
    let src = &st.sources[0];
    let sp = unsafe { &*src.spec };
    let cs = exec(2, node, 0, 1, &[])?[3];
    let expr0 = list_nth(scope_pg::plan_fields(cs, 0, 7)?[1], 0)?;
    let lbl = if sp.is_table {
        c"Table".as_ptr()
    } else {
        c"Index".as_ptr()
    };
    let rname = cat(3, u64::from(sp.relid), 4, 1, &[])?[0];
    let _ = exec(2, es, 11, 2, &[p2u(lbl), rname])?;
    if st.nsources != 1 {
        let _ = exec(
            2,
            es,
            12,
            2,
            &[p2u(c"Partitions Considered".as_ptr()), st.nsources as u64],
        )?;
    }
    if src.rel != 0 {
        let nk = if st.started { st.nscope_keys } else { -1 };
        let _ = exec(
            2,
            es,
            14,
            2,
            &[
                src.rel,
                p2u(src.spec),
                expr0,
                nk as u64,
                p2u(st.fallback),
                node,
                ancestors,
            ],
        )?;
    }
    let src_lbl = if !st.fallback.is_null() {
        c"Join".as_ptr()
    } else {
        c"Member scan".as_ptr()
    };
    let _ = exec(2, es, 11, 2, &[p2u(c"Scope Source".as_ptr()), p2u(src_lbl)])?;
    if !st.started || !st.fallback.is_null() {
        return Ok(());
    }
    let _ = exec(
        2,
        es,
        12,
        2,
        &[p2u(c"Scope Members".as_ptr()), st.members as u64],
    )?;
    if st.nsources == 1 && src.router != 0 {
        let rc = exec(5, src.ops, 3, 0, &[src.router])?;
        let _ = exec(2, es, 12, 2, &[p2u(c"Scope Granules Kept".as_ptr()), rc[0]])?;
        let _ = exec(
            2,
            es,
            12,
            2,
            &[p2u(c"Scope Granules Total".as_ptr()), rc[1]],
        )?;
    }
    let unnest = spec_is_unnest(src.scan_spec)?;
    let _ = exec(
        2,
        es,
        15,
        2,
        &[
            p2u(&st.stats),
            st.workers as u64,
            p2u(st.serial_because),
            u64::from(unnest),
        ],
    )?;
    Ok(())
}
pub unsafe extern "C" fn sift_rs_scope_scan_cb(
    op: u32,
    node: *mut c_void,
    a: *mut c_void,
    b: *mut c_void,
    c: c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let nd = p2u(node);
            if op == 0 {
                return scan_begin(nd, p2u(a), c);
            }
            let rs_ptr = u2p::<ScopeScanRt>(exec(2, nd, 5, 1, &[0, 0])?[0]);
            let st = &mut *rs_ptr;
            match op {
                1 => {
                    let sl = scan_next(nd, st)?;
                    *out_ptr = u2p(sl);
                }
                2 => {
                    if !st.started {
                        scan_run(nd, st)?;
                    }
                    *out_ptr = if st.fallback.is_null() {
                        ptr::null_mut()
                    } else {
                        u2p(1)
                    };
                }
                3 => scan_end(nd, st)?,
                4 => {
                    scan_reset(st)?;
                    let _ = exec(2, nd, 0, 0, &[0, 0, 0, 0, 0, 0, 0, 9])?;
                }
                5 => scan_explain(nd, st, p2u(a), p2u(b))?,
                _ => {}
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
