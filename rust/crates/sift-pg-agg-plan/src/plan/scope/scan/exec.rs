use super::*;
use crate::plan::host::scope::summary;
use crate::plan::scope::pg::cat;
use crate::plan::scope::pg::cat::tail;
use crate::plan::scope::pg::exec;
use crate::plan::scope::pg::nodes;
use core::ffi::c_void;
use core::mem;
use sift_abi::PgNode;
use sift_pg_base::raw_enum;
use sift_pg_base::zero::FromZeros;
/* ---- ScopeScanState CustomScan lifecycle ---- */
pub fn price_f64(prices: u64, idx: i32) -> Result<f64, SiftError> {
    let sp = nodes::string_value(list_nth(prices, idx)?)?;
    let s = unsafe { crate::guard::cstr_or_empty(sp.cast::<c_char>()) };
    Ok(s.parse::<f64>().unwrap_or(0.0))
}
#[inline]
pub fn spec_is_unnest(spec: *const CSiftAggSpec) -> Result<bool, SiftError> {
    if spec.is_null() {
        return Ok(false);
    }
    Ok(exec::spec_unnest(spec.cast_mut().cast::<c_void>().cast())? != 0)
}
pub fn scan_source_unpack(
    src: &mut ScopeScanSource,
    ps: *mut PgNode,
    scope: u64,
    scan: u64,
    prices: u64,
) -> Result<(), SiftError> {
    src.spec = summary::scope_spec_unpack(scope as usize as *mut PgNode)?.cast();
    let params = exec::parameters(ps)?;
    src.scan_spec =
        summary::spec_unpack(scan as usize as *mut PgNode, params as usize as *mut PgNode)?.cast();
    let _ = exec::host_operation(
        exec::HostOperation::Group,
        src.scan_spec.cast::<c_void>().cast(),
        9,
        [ps as usize as u64],
    )?[0];
    src.open = price_f64(prices, 0)?;
    src.body = price_f64(prices, 1)?;
    src.out = price_f64(prices, 2)?;
    src.parts = price_f64(prices, 5)?;
    src.part_cost = price_f64(prices, 6)?;
    let sp = unsafe { &*src.spec };
    src.ops =
        summary::store_ops_require(u64::from(sp.relid), u64::from(sp.is_table))? as usize as u64;
    Ok(())
}
pub fn scan_source_begin(
    src: &mut ScopeScanSource,
    ps: *mut PgNode,
    scope: u64,
    scan: u64,
    prices: u64,
) -> Result<(), SiftError> {
    unsafe {
        scan_source_unpack(src, ps, scope, scan, prices)?;
        let sp = &*src.spec;
        src.rel = (cat::source_open(u64::from(sp.relid), u64::from(sp.is_table))?) as usize as u64;
        if sp.is_table {
            src.heap = src.rel;
            let qcx = exec::plan_state(ps)?.2;
            let ss = &*src.scan_spec;
            let iqual = exec::spec_index_qual(src.scan_spec.cast::<c_void>().cast())?;
            src.table_quals = exec::host_operation(
                exec::HostOperation::Scope,
                src.ops as usize as *mut PgNode,
                14,
                [
                    src.rel,
                    iqual as usize as u64,
                    (ss.jsonqual) as usize as u64,
                    qcx as usize as u64,
                ],
            )?[0];
        } else {
            let indrelid = tail::relation_attr(src.rel, 1)?.3;
            src.heap = (cat::table_open(indrelid)?) as usize as u64;
            let _ = exec::host_operation(
                exec::HostOperation::Group,
                ps,
                11,
                [
                    (src.scan_spec.cast::<c_void>()) as usize as u64,
                    src.rel,
                    ((&raw mut src.keys).cast::<c_void>()) as usize as u64,
                    ((&raw mut src.nkeys).cast::<c_void>()) as usize as u64,
                    ((&raw mut src.rtkeys).cast::<c_void>()) as usize as u64,
                    ((&raw mut src.nrt).cast::<c_void>()) as usize as u64,
                ],
            )?[0];
        }
        Ok(())
    }
}
pub fn scan_begin(node: *mut PgNode, estate: *mut PgNode, eflags: i32) -> Result<(), SiftError> {
    unsafe {
        let ps0 = exec::plan_state(node)?;
        let cs = ps0.3;
        let priv_l = nodes::plan_initplan_fields(cs)?.3;
        let scopes = list_nth(priv_l, 0)?;
        let scans = list_nth(priv_l, 1)?;
        let prices = list_nth(priv_l, 2)?;
        let first_price = list_nth(prices, 0)?;
        let kept = (sift_agg_scope_parts_kept(cs.cast_const().cast(), node.cast(), eflags)) as usize
            as u64;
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
            stats: sift_pg_base::zero::FromZeros::new_zeroed(),
            members: 0,
            nscope_keys: 0,
            join: price_f64(first_price, 4)?,
            pairs: price_f64(first_price, 3)?,
            fallback: ptr::null(),
        });
        let psafe = nodes::integer_value(list_nth(first_price, 7)?)? != 0;
        let pw_plan = if list_len(first_price)? > 8 {
            nodes::integer_value(list_nth(first_price, 8)?)? as i32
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
        let cplans = nodes::scan_flags(cs)?.0;
        let mut cps = 0u64;
        for i in 0..list_len(cplans)? {
            let ch = exec::init_node(
                list_nth(cplans, i)? as usize as *mut PgNode,
                estate,
                eflags as u64,
            )?;
            cps = lappend(cps, ch)?;
        }
        let _ = exec::set_child_states(node, cps as usize as *mut PgNode)?;
        let cexpr0 = list_nth(nodes::scan_flags(cs)?.1, 0)?;
        rt.key = exec::init_expression(cexpr0 as usize as *mut PgNode, node)?;
        let kty = expr_type_mod_coll(cexpr0)?.0;
        rt.key_type = if (*rt.sources[0].spec).key_array {
            nodes::type_element(u64::from(kty))? as u32
        } else {
            kty
        };
        let raw = Box::into_raw(rt);
        let _ = exec::own(
            ps0.2,
            raw.cast(),
            (drop_scope_scan_rt as *const ()).cast_mut().cast(),
        )?;
        let _ = exec::scope_shell(node, 1, raw.cast())?;
        Ok(())
    }
}
pub fn run_keys(st: &ScopeScanRt, econtext: *mut PgNode) -> Result<(Vec<u64>, i32), SiftError> {
    unsafe {
        let ev = exec::evaluate(st.key as usize as *mut PgNode, econtext)?;
        if ev.1 != 0 {
            return Ok((Vec::new(), 0));
        }
        if !((*st.sources[0].spec).key_array) {
            return Ok((vec![ev.0], 1));
        }
        let tyi = tail::type_layout(u64::from(st.key_type))?;
        let dec = tail::array_values(ev.0, u64::from(st.key_type), tyi.0, tyi.1, tyi.2)?;
        let m = dec.0 as usize;
        let els = crate::guard::opt_slice(u2p::<u64>(dec.1), m);
        let nls = crate::guard::opt_slice(u2p::<bool>(dec.2), m);
        let mut vals: Vec<u64> = Vec::with_capacity(m);
        for i in 0..m {
            if !nls[i] {
                vals.push(els[i]);
            }
        }
        let cmp_finfo = tail::type_operators(u64::from(st.key_type), 0x40)?.2;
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
    let vr = crate::plan::scope::pg::cat_ops::rel_card_view(
        u64::from(sp.relid),
        false,
        sp.member_col as u64,
        true,
    )?;
    let ndv = f64::from_bits(vr[3]);
    if vr[0] != 0 && ndv > 0.0 {
        return Ok(ndv);
    }
    let h_oid = tail::relation_info(src.heap as usize as *mut PgNode)?[0];
    let st = tail::column_statistics(h_oid, hatt as u64, src.heap as usize as *mut PgNode)?;
    if st.0 != 0 {
        let d = f64::from_bits(st.1);
        let rows = if vr[0] != 0 && vr[2] > 0 {
            vr[2] as f64
        } else {
            f64::from_bits(st.2)
        };
        return Ok(if d < 0.0 { -d * rows.max(1.0) } else { d });
    }
    Ok(0.0)
}
pub fn array_bytes(src: &ScopeScanSource) -> Result<usize, SiftError> {
    let sp = unsafe { &*src.spec };
    Ok(tail::member_array_bytes(
        src.rel as usize as *mut PgNode,
        src.members.member.cast(),
        u64::from(src.members.n),
        sp.member_col as u64,
    )? as usize)
}
pub fn use_hash_filter(src: &ScopeScanSource) -> Result<bool, SiftError> {
    let sp = unsafe { &*src.spec };
    let unnest = spec_is_unnest(src.scan_spec)?;
    let max_bytes = exec::setup_costs()?.2 as usize;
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
            let rc = exec::host_operation(
                exec::HostOperation::Store,
                src.ops as usize as *mut PgNode,
                3,
                [src.router],
            )?;
            kept = rc[0] as i64;
            total = rc[1] as i64;
            rparts = f64::from_bits(rc[2]);
            if total > 0 && !sp.is_table {
                let lead = exec::host_operation(
                    exec::HostOperation::Scope,
                    src.ops as usize as *mut PgNode,
                    12,
                    [u64::from(sp.relid)],
                )?[0] as i64 as i32;
                if lead == sp.member_col {
                    let ik = tail::relation_shape(src.rel as usize as *mut PgNode)?.3 as usize
                        as *mut PgNode;
                    let hatt = *ik.cast::<i16>().add((sp.member_col - 1) as usize);
                    ndv = member_ndv(src, hatt)?;
                }
            }
        }
        let guc = guc_snapshot()?.0;
        let (_, _, _, _, _, par_setup) = cost_snapshot()?;
        Ok(source_scan_price(
            sift_scope_plan::scan::SourceScanPriceArgs {
                members_n: src.members.n,
                has_router: src.router != 0,
                kept_granules: kept,
                total_granules: total,
                router_nparts: rparts,
                source_parts: src.parts,
                lead_member_ndv: ndv,
                open_cost: src.open,
                body_cost: src.body,
                part_cost: src.part_cost,
                out_cost: src.out,
                with_out,
                par_workers: st.par_workers,
                is_table: sp.is_table,
                parallel_scan: (guc & 32) != 0,
                leader_participation: (guc & 64) != 0,
                parallel_setup_cost: par_setup,
            },
        ))
    }
}
pub fn member_bytes(src: &ScopeScanSource) -> Result<usize, SiftError> {
    let sp = unsafe { &*src.spec };
    let pairs = src.members.n as usize * (mem::size_of::<u64>() + mem::size_of::<u32>());
    if src.members.n > 0 && src.members.member.is_null() {
        return Ok(pairs);
    }
    let att = tail::relation_attr(src.rel, sp.member_col as u64)?;
    let byval = (att.2 & 1) != 0;
    let ab = if byval { 0 } else { array_bytes(src)? };
    Ok(pairs + ab + weight_capacity(src)? as usize * mem::size_of::<CSiftScopeMemberWeight>())
}
pub fn scan_members(st: &mut ScopeScanRt, si: usize, snap: u64) -> Result<(), SiftError> {
    unsafe {
        let src = st.sources[si];
        let sp = &*src.spec;
        let att = tail::relation_attr(src.rel, sp.member_col as u64)?;
        let typid = att.0 as u32;
        let attlen = att.1 as i64 as i16;
        let byval = (att.2 & 1) != 0;
        let align = (att.2 >> 8) as u8;
        let scale = if nodes::type_native(u64::from(typid))? == 0 {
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
                let tc = tail::type_operators(u64::from(typid), 0xC0)?;
                weights.cmp = u2p(tc.2);
                weights.hash = u2p(tc.3);
            }
            let cur_cx = exec::current_context()?;
            let bytes = cap as usize * mem::size_of::<CSiftScopeMemberWeight>();
            weights.entries = exec::huge_zero(cur_cx, bytes as u64)?.cast();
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
            let _ = exec::set_aggspec_scope_weights(
                new_sp.cast::<c_void>().cast(),
                (&raw const weights).cast_mut().cast::<c_void>().cast(),
            )?;
            spec_ptr = new_sp;
        }
        if sp.is_table {
            if unnest {
                let _ = exec::host_operation(
                    exec::HostOperation::Scope,
                    src.ops as usize as *mut PgNode,
                    17,
                    [
                        (spec_ptr.cast::<c_void>()) as usize as u64,
                        st.group,
                        src.rel,
                        snap,
                        src.router,
                        ((&raw mut st.stats).cast::<c_void>()) as usize as u64,
                    ],
                )?[0];
            } else {
                let _ = exec::host_operation(
                    exec::HostOperation::Scope,
                    src.ops as usize as *mut PgNode,
                    16,
                    [
                        (spec_ptr.cast::<c_void>()) as usize as u64,
                        st.group,
                        src.rel,
                        src.table_quals,
                        snap,
                        ((&raw mut st.stats).cast::<c_void>()) as usize as u64,
                    ],
                )?[0];
            }
            return Ok(());
        }
        let members_arr = if use_hash_filter(&src)? {
            core::ptr::null_mut()
        } else {
            (tail::construct_array(
                src.members.member.cast(),
                u64::from(typid),
                i64::from(attlen) as u64,
                u64::from(byval),
                u64::from(align),
                u64::from(src.members.n),
            )?)
            .cast::<PgNode>()
        };
        let (_, _, max_pw, _) = guc_snapshot()?;
        st.serial_because = if max_pw > 0 {
            st.serial_why
        } else {
            ptr::null()
        };
        let r = exec::host_operation(
            exec::HostOperation::Cache,
            spec_ptr.cast::<c_void>().cast(),
            src.heap,
            [
                src.rel,
                src.ops,
                (members_arr) as usize as u64,
                src.router,
                src.nkeys as u64,
                (src.keys) as usize as u64,
                (src.rtkeys) as usize as u64,
                src.nrt as u64,
                sp.member_col as u64,
                st.group,
                snap,
                (st.serial_because.cast_mut().cast::<c_void>()) as usize as u64,
                u64::from(unnest),
                ((&raw mut st.stats).cast::<c_void>()) as usize as u64,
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
    qcx: *mut PgNode,
    keys_in: &[u64],
    by_key: bool,
    desc: *mut PgNode,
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
            let kb = exec::context_alloc(
                st.gcx as usize as *mut PgNode,
                (keys_in.len().max(1) * 8) as u64,
            )?;
            crate::guard::opt_slice_mut(kb.cast::<u64>(), keys_in.len()).copy_from_slice(keys_in);
            st.scope_keys = kb.cast();
            st.groups = exec::context_zero(
                st.gcx as usize as *mut PgNode,
                (keys_in.len().max(1) * 8) as u64,
            )?
            .cast();
            kb
        } else {
            keys_in.as_ptr().cast_mut().cast::<c_void>().cast()
        };
        for i in 0..ns {
            let src = st.sources[i];
            let sp = &*src.spec;
            let mty = tail::relation_attr(src.rel, sp.member_col as u64)?.0;
            if n > 0 {
                let _ = exec::host_operation(
                    exec::HostOperation::Scope,
                    src.ops as usize as *mut PgNode,
                    18,
                    [
                        src.heap,
                        src.rel,
                        sp.ord as u64,
                        snap,
                        u64::from(st.key_type),
                        (keys_ptr) as usize as u64,
                        n as u64,
                        mty,
                        (src.keys) as usize as u64,
                        src.nkeys as u64,
                        st.gcx,
                        u64::from(by_key),
                        (km.as_mut_ptr().add(i * ng).cast::<c_void>()) as usize as u64,
                        (kr.as_mut_ptr().add(i * ng).cast::<c_void>()) as usize as u64,
                    ],
                )?[0];
            }
            for g in 0..ng {
                let idx = i * ng + g;
                st.sources[i].members = km[idx];
                st.sources[i].router = kr[idx];
                let _ = exec::host_operation(
                    exec::HostOperation::Group,
                    core::ptr::null_mut(),
                    12,
                    [],
                )?[0];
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
        let (total_m, verdict) = eval_scan_groups(sift_scope_plan::scan::EvalScanGroupsArgs {
            by_key,
            nkeys: n,
            max_keys: SCOPE_TOPK_MAX_KEYS,
            work_mem_bytes,
            join_cost: st.join,
            est_pairs: st.pairs,
            first_out_cost: st.sources[0].out,
            cells: &cells,
        });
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
                st.group = exec::host_operation(
                    exec::HostOperation::Group,
                    st.sources[0].scan_spec.cast::<c_void>().cast(),
                    0,
                    [st.gcx, desc as usize as u64],
                )?[0];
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
                let _ = exec::switch_context(qcx)?;
                let _ = exec::host_operation(
                    exec::HostOperation::Group,
                    st.group as usize as *mut PgNode,
                    1,
                    [],
                )?[0];
                let _ = exec::switch_context(st.gcx as usize as *mut PgNode)?;
            }
        }
        Ok(())
    }
}
pub fn scan_run(node: *mut PgNode, st: &mut ScopeScanRt) -> Result<(), SiftError> {
    unsafe {
        let ps0 = exec::plan_state(node)?;
        let ps1 = exec::scan_state(node)?;
        let old = exec::switch_context(ps0.2)?;
        let desc = exec::slot_desc(ps1.0)?;
        let by_key = (*st.sources[0].spec).by_key;
        st.started = true;
        st.gcx = exec::create_context(
            ps0.2,
            c"sift agg scope groups"
                .as_ptr()
                .cast_mut()
                .cast::<c_void>()
                .cast(),
        )? as usize as u64;
        let (keys, n) = run_keys(st, ps0.0)?;
        st.nscope_keys = i64::from(n);
        let _ = exec::switch_context(st.gcx as usize as *mut PgNode)?;
        for i in 0..st.nsources {
            let src = st.sources[i];
            let is_tab = (*src.spec).is_table;
            let _ = cat::source_enter(src.rel, u64::from(is_tab), ps0.1)?;
            if is_tab {
                let _ = exec::host_operation(
                    exec::HostOperation::Scope,
                    src.ops as usize as *mut PgNode,
                    15,
                    [src.rel, src.table_quals, ps0.0 as usize as u64],
                )?[0];
            } else if src.nrt > 0 {
                let _ = exec::runtime_keys(ps0.0, src.rtkeys.cast(), src.nrt as u64)?;
            }
        }
        if scan_run_verdict(sift_scope_plan::scan::ScanRunVerdictArgs {
            by_key,
            nkeys: n,
            max_keys: SCOPE_TOPK_MAX_KEYS,
            over_mem: false,
            bytes: 0,
            work_mem_bytes: 1,
            cost: 0.0,
            join_cost: 1.0,
            est_pairs: 0.0,
            actual_pairs: 0,
        }) == ScanRunVerdict::TooManyKeys
        {
            st.fallback = c"the statement names too many scope keys".as_ptr();
        } else if !by_key || n > 0 {
            scan_run_groups(st, ps0.1 as usize as u64, ps0.2, &keys, by_key, desc)?;
        }
        let _ = exec::switch_context(old)?;
        Ok(())
    }
}
pub fn scan_next(node: *mut PgNode, st: &mut ScopeScanRt) -> Result<*mut PgNode, SiftError> {
    unsafe {
        let ps1 = exec::scan_state(node)?;
        let slot = ps1.0;
        let _ = exec::clear_tuple(slot)?;
        let _ = exec::switch_context(ps1.3)?;
        let sl = exec::slot_cells(slot)?;
        if !((*st.sources[0].spec).by_key) {
            if exec::host_operation(
                exec::HostOperation::Group,
                st.group as usize as *mut PgNode,
                3,
                [sl.2, sl.3],
            )?[0]
                != 0
            {
                return Ok(exec::store_virtual(slot)?);
            }
            return Ok(core::ptr::null_mut());
        }
        let natts = sl.1 as usize;
        while st.key_at < st.nscope_keys {
            let grp = (*st.groups.add(st.key_at as usize)) as usize as *mut PgNode;
            if grp.is_null() {
                break;
            }
            if exec::host_operation(exec::HostOperation::Group, grp, 3, [sl.2, sl.3])?[0] != 0 {
                *u2p::<u64>(sl.2).add(natts - 1) = *st.scope_keys.add(st.key_at as usize);
                *u2p::<bool>(sl.3).add(natts - 1) = false;
                return Ok(exec::store_virtual(slot)?);
            }
            st.key_at += 1;
        }
        Ok(core::ptr::null_mut())
    }
}
pub fn scan_reset(st: &mut ScopeScanRt) -> Result<(), SiftError> {
    unsafe {
        if !st.groups.is_null() {
            for &grp in sift_pg_base::guard::opt_slice(st.groups, st.nscope_keys.max(0) as usize) {
                if grp != 0 {
                    let _ = exec::host_operation(
                        exec::HostOperation::Group,
                        grp as usize as *mut PgNode,
                        2,
                        [],
                    )?[0];
                }
            }
        } else if st.group != 0 {
            let _ = exec::host_operation(
                exec::HostOperation::Group,
                st.group as usize as *mut PgNode,
                2,
                [],
            )?[0];
        }
        st.group = 0;
        st.groups = ptr::null_mut();
        if st.gcx != 0 {
            let _ = exec::delete_context(st.gcx as usize as *mut PgNode)?;
            st.gcx = 0;
        }
        st.scope_keys = ptr::null_mut();
        st.key_at = 0;
        st.stats = FromZeros::new_zeroed();
        st.members = 0;
        st.nscope_keys = 0;
        st.workers = 0;
        st.serial_because = ptr::null();
        st.started = false;
        st.fallback = ptr::null();
        for i in 0..st.nsources {
            let _ = exec::host_operation(
                exec::HostOperation::Group,
                st.sources[i].scan_spec.cast::<c_void>().cast(),
                10,
                [],
            )?[0];
        }
        Ok(())
    }
}
pub fn scan_end(node: *mut PgNode, st: &mut ScopeScanRt) -> Result<(), SiftError> {
    scan_reset(st)?;
    let cps = exec::scan_state(node)?.1 as usize as u64;
    for i in 0..list_len(cps)? {
        let _ = exec::end_node(list_nth(cps, i)? as usize as *mut PgNode)?;
    }
    for i in 0..st.nsources {
        let src = st.sources[i];
        let is_tab = unsafe { (*src.spec).is_table };
        if !is_tab {
            let _ = cat::table_close(src.heap as usize as *mut PgNode, PG_LOCK_NO_LOCK)?;
        }
        let _ = cat::source_close(src.rel as usize as *mut PgNode, u64::from(is_tab))?;
    }
    Ok(())
}
pub fn scan_explain(
    node: *mut PgNode,
    st: &ScopeScanRt,
    ancestors: *mut PgNode,
    es: *mut PgNode,
) -> Result<(), SiftError> {
    let src = &st.sources[0];
    let sp = unsafe { &*src.spec };
    let cs = exec::plan_state(node)?.3;
    let expr0 = list_nth(nodes::scan_flags(cs)?.1, 0)?;
    let lbl = if sp.is_table {
        c"Table".as_ptr()
    } else {
        c"Index".as_ptr()
    };
    let rname = tail::relation_name(u64::from(sp.relid))?;
    let _ = exec::explain_label(es, lbl.cast_mut().cast::<c_void>().cast(), rname)?;
    if st.nsources != 1 {
        let _ = exec::explain_count(
            es,
            c"Partitions Considered"
                .as_ptr()
                .cast_mut()
                .cast::<c_void>()
                .cast(),
            st.nsources as u64,
        )?;
    }
    if src.rel != 0 {
        let nk = if st.started { st.nscope_keys } else { -1 };
        let _ = exec::explain_scan(
            es,
            src.rel,
            src.spec.cast::<c_void>().cast(),
            expr0,
            nk as u64,
            st.fallback.cast_mut().cast::<c_void>().cast(),
            node,
            ancestors,
        )?;
    }
    let src_lbl = if !st.fallback.is_null() {
        c"Join".as_ptr()
    } else {
        c"Member scan".as_ptr()
    };
    let _ = exec::explain_label(
        es,
        c"Scope Source".as_ptr().cast_mut().cast::<c_void>().cast(),
        src_lbl.cast_mut().cast::<c_void>().cast(),
    )?;
    if !st.started || !st.fallback.is_null() {
        return Ok(());
    }
    let _ = exec::explain_count(
        es,
        c"Scope Members".as_ptr().cast_mut().cast::<c_void>().cast(),
        st.members as u64,
    )?;
    if st.nsources == 1 && src.router != 0 {
        let rc = exec::host_operation(
            exec::HostOperation::Store,
            src.ops as usize as *mut PgNode,
            3,
            [src.router],
        )?;
        let _ = exec::explain_count(
            es,
            c"Scope Granules Kept"
                .as_ptr()
                .cast_mut()
                .cast::<c_void>()
                .cast(),
            rc[0],
        )?;
        let _ = exec::explain_count(
            es,
            c"Scope Granules Total"
                .as_ptr()
                .cast_mut()
                .cast::<c_void>()
                .cast(),
            rc[1],
        )?;
    }
    let unnest = spec_is_unnest(src.scan_spec)?;
    let _ = exec::explain_union(
        es,
        (&raw const st.stats).cast_mut().cast::<c_void>().cast(),
        st.workers as u64,
        st.serial_because.cast_mut().cast::<c_void>().cast(),
        u64::from(unnest),
    )?;
    Ok(())
}
raw_enum!(ScopeScanStep { Next = 1, ChooseJoin = 2, End = 3, Rescan = 4, Explain = 5 });
pub unsafe extern "C" fn sift_rs_scope_scan_cb(
    op: u32,
    node: *mut PgNode,
    a: *mut c_void,
    b: *mut c_void,
    c: c_int,
    out_ptr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let nd = node;
            if op == 0 {
                return scan_begin(nd.cast(), a.cast(), c);
            }
            let rs_ptr =
                exec::scope_shell(nd.cast(), 0, core::ptr::null_mut())?.cast::<ScopeScanRt>();
            let st = &mut *rs_ptr;
            match ScopeScanStep::from_raw(op) {
                Some(ScopeScanStep::Next) => {
                    let sl = scan_next(nd.cast(), st)?;
                    *out_ptr = sl.cast();
                }
                Some(ScopeScanStep::ChooseJoin) => {
                    if !st.started {
                        scan_run(nd.cast(), st)?;
                    }
                    *out_ptr = if st.fallback.is_null() {
                        ptr::null_mut()
                    } else {
                        u2p(1)
                    };
                }
                Some(ScopeScanStep::End) => scan_end(nd.cast(), st)?,
                Some(ScopeScanStep::Rescan) => {
                    scan_reset(st)?;
                    let _ = exec::custom_rescan(nd.cast())?;
                }
                Some(ScopeScanStep::Explain) => scan_explain(nd.cast(), st, a.cast(), b.cast())?,
                _ => {}
            }
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
