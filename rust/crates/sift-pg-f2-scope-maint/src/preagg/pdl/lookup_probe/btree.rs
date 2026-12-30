use crate::preagg::pdl::lookup_probe::*;
pub(super) fn lookup_btree_key(
    r: &CPdlListLookupResolved,
    idx: *mut sift_abi::HostRel,
    col: usize,
) -> Result<i8, SiftError> {
    unsafe {
        let att = *(sift_pdl_indkey(idx.cast())).add(col);
        let key = if att <= 0 {
            -1i8
        } else if att == r.lk_attr {
            0
        } else if att == r.key[0] {
            1
        } else if att == r.key[1] {
            2
        } else {
            -1
        };
        if key < 0 {
            return Ok(-1);
        }
        let (opfamily, coll, opcintype) = (
            *(sift_pdl_opfamily(idx.cast())).add(col),
            *(sift_pdl_indcollation(idx.cast())).add(col),
            *(sift_pdl_opcintype(idx.cast())).add(col),
        );
        let om = sift_pdl_pg_get_opfamily_member(
            PDL_BTEQUAL_STRAT,
            u64::from(opfamily),
            u64::from(PDL_TEXTOID),
            u64::from(PDL_TEXTOID),
        )?;
        if om == 0 {
            return Ok(-1);
        }
        let oc = sift_pdl_pg_get_opcode(om)?;
        if oc as u32 != PDL_F_TEXTEQ {
            return Ok(-1);
        }
        let det = sift_pdl_pg_get_collation_isdeterministic(u64::from(coll))?;
        if det == 0 {
            return Ok(-1);
        }
        for ltype in [opcintype, PDL_TEXTOID] {
            if sift_pdl_pg_get_opfamily_proc(
                PDL_BTORDER_PROC,
                u64::from(opfamily),
                u64::from(ltype),
                u64::from(PDL_TEXTOID),
            )? == 0
            {
                return Ok(-1);
            }
        }
        Ok(key)
    }
}
pub(super) fn eval_lookup_btree(
    r: &CPdlListLookupResolved,
    idx: *mut sift_abi::HostRel,
    cand: &mut BtreeCand,
) -> Result<bool, SiftError> {
    let nind = sift_pdl_index_nkeys(idx.cast()) as c_int;
    let nprefix = (nind as usize).min(DERIVED_LOOKUP_MAX_KEYS);
    let mut keys = [-1i8; DERIVED_LOOKUP_MAX_KEYS];
    for (i, slot) in keys.iter_mut().take(nprefix).enumerate() {
        *slot = lookup_btree_key(r, idx, i)?;
    }
    let last_key =
        unsafe { crate::host::sift_rs_lookup_btree_last_key(keys.as_ptr(), nprefix as c_int) };
    let partial = sift_pdl_has_predicate(idx.cast()) != 0;
    if last_key < 0 || (partial && r.qual.is_null()) {
        return Ok(false);
    }
    let want = if r.key[1] != 0 { 7u32 } else { 3u32 };
    *cand = BtreeCand {
        idx,
        ..BtreeCand::default()
    };
    let mut indexpr_iter = None;
    let mut nconst = 0i32;
    for i in 0..nprefix {
        let a = unsafe { *(sift_pdl_indkey(idx.cast())).add(i) };
        let mut expr = ptr::null_mut();
        let k = keys[i];
        if a == 0 {
            if r.qual.is_null() || (i as i32) > last_key {
                break;
            }
            if indexpr_iter.is_none() {
                let re = sift_pdl_pg_sys_cache_get_attr(PDL_ANUM_INDPRS, idx.cast())?;
                indexpr_iter = Some(list_ptrs(re.cast()));
            }
            expr = indexpr_iter
                .as_mut()
                .and_then(Iterator::next)
                .unwrap_or(ptr::null_mut());
            let ec = sift_pdl_pg_eval_const_expressions(expr.cast())?;
            expr = ec.cast();
            sift_pdl_pg_fix_opfuncids(ec)?;
        }
        if k >= 0 && (cand.mask & (1u32 << (k as u32))) == 0 {
            let np = cand.nprobe as usize;
            cand.mask |= 1u32 << (k as u32);
            cand.dyn_k[np] = k;
            let coll = unsafe { *(sift_pdl_indcollation(idx.cast())).add(i) };
            sift_pdl_pg_scan_key_entry_initialize(
                0,
                (i + 1) as i64,
                cand.sk[np].as_mut_ptr().cast(),
                u64::from(PDL_TEXTOID),
                u64::from(coll),
                u64::from(PDL_F_TEXTEQ),
                0,
            )?;
            cand.nprobe += 1;
            if cand.mask == want {
                break;
            }
            continue;
        }
        let np = cand.nprobe as usize;
        if !r.qual.is_null()
            && match_const_scankey(
                idx,
                i,
                a,
                expr.cast(),
                r.qual,
                cand.sk[np].as_mut_ptr().cast(),
                &mut cand.const_len[np],
                &mut cand.const_byval[np],
            )?
        {
            cand.dyn_k[np] = -1;
            cand.nprobe += 1;
            nconst += 1;
            continue;
        }
        break;
    }
    let mut scored = sift_f2_part::lookup::dict::BtreePrefixScore::default();
    let is_unique = (rel_indflags(idx.cast()) & 4) != 0;
    if !crate::host::sift_rs_lookup_btree_score(
        cand.mask,
        want,
        is_unique,
        partial,
        nconst,
        nind,
        &mut scored,
    ) {
        return Ok(false);
    }
    if partial {
        let pr = sift_pdl_pg_relation_get_index_predicate(idx.cast())?;
        let imp = sift_pdl_pg_predicate_implied_by(pr, r.qual.cast())?;
        if imp == 0 {
            return Ok(false);
        }
    }
    cand.score = scored.score;
    Ok(true)
}
#[repr(C)]
pub(crate) struct BtreeEvalSub {
    kind: i32,
    matched: bool,
    r: *const CPdlListLookupResolved,
    idx: *mut sift_abi::HostRel,
    cand: *mut BtreeCand,
}
pub(crate) fn subxact_eval_btree(arg: *mut BtreeEvalSub) {
    unsafe {
        pg_call(|| {
            let ev = &mut *arg;
            ev.matched = eval_lookup_btree(&*ev.r, ev.idx, &mut *ev.cand)?;
            Ok(())
        });
    }
}
pub(super) fn lookup_btree_candidate(
    r: &CPdlListLookupResolved,
    snap: *mut sift_abi::HostSnap,
    idx: *mut sift_abi::HostRel,
    cand: &mut BtreeCand,
) -> Result<bool, SiftError> {
    if sift_pdl_btree_usable(idx.cast(), snap) == 0 {
        return Ok(false);
    }
    if sift_pdl_has_predicate(idx.cast()) == 0 && sift_pdl_no_expr(idx.cast()) != 0 {
        return eval_lookup_btree(r, idx, cand);
    }
    let mut ev = BtreeEvalSub {
        kind: 6,
        matched: false,
        r,
        idx,
        cand,
    };
    let sx = sift_pdl_pg_run_in_subxact(
        (&raw mut ev).cast(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        core::ptr::null_mut(),
        PDL_SUBXACT_ROLLBACK,
        0,
    )?;
    let e = sx;
    if e.is_null() {
        return Ok(ev.matched);
    }
    let code = sift_pdl_error_code(e);
    if !list_lookup_prepare_error_rs(code) {
        sift_pdl_pg_error_rethrow(e)?;
    }
    sift_pdl_pg_free_error_data(e)?;
    Ok(false)
}
pub(super) fn pack_lookup_probe(
    cand: &BtreeCand,
    cx: *mut sift_abi::HostMemCtx,
    size_out: &mut usize,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut bytes = size_of::<LookupProbeHdr>();
        let nprobe = cand.nprobe as usize;
        for i in 0..nprobe {
            if cand.dyn_k[i] < 0 {
                let mut sko = [0u64; 5];
                sift_pdl_scan_key(cand.sk[i].as_ptr().cast(), sko.as_mut_ptr().cast());
                let de = sift_pdl_pg_datum_estimate_space(
                    i64::from(cand.const_len[i]),
                    sko[4],
                    u64::from(cand.const_byval[i]),
                )?;
                bytes += de as usize;
            }
        }
        let ma = sift_pdl_pg_memory_context_alloc_zero(cx, bytes as u64)?;
        let probe = ma as *mut LookupProbeHdr;
        *size_out = bytes;
        let probe_ref = &mut *probe;
        probe_ref.index = if !cand.idx.is_null() {
            rel_oid(cand.idx.cast())
        } else {
            0
        };
        probe_ref.mask = cand.mask;
        probe_ref.nkeys = cand.nprobe;
        let mut args = probe.cast::<u8>().add(size_of::<LookupProbeHdr>());
        for i in 0..nprobe {
            let mut sko = [0u64; 5];
            sift_pdl_scan_key(cand.sk[i].as_ptr().cast(), sko.as_mut_ptr().cast());
            (*probe).keys[i] = LookupProbeKey {
                att: sko[0] as i16,
                dynamic: cand.dyn_k[i],
                _pad0: 0,
                subtype: sko[1] as u32,
                collation: sko[2] as u32,
                proc: sko[3] as u32,
            };
            if cand.dyn_k[i] < 0 {
                let ds = sift_pdl_pg_datum_serialize(
                    i64::from(cand.const_len[i]),
                    args.cast(),
                    sko[4],
                    u64::from(cand.const_byval[i]),
                )?;
                args = ds.cast();
            }
        }
        Ok(probe.cast())
    }
}
pub(crate) fn derived_lookup_plan_rs(
    r: &CPdlListLookupResolved,
    snap: *mut sift_abi::HostSnap,
    cx: *mut sift_abi::HostMemCtx,
    size: &mut usize,
    status: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    let il = sift_pdl_pg_relation_get_index_list(r.heap[1].cast())?;
    let oids = il;
    let mut best = BtreeCand::default();
    let mut blocked = false;
    for oid in unsafe { sift_pg_base::pg::ast::list_iter_oid(oids.cast()) } {
        let (ok, idx) = list_lookup_open_index_rs(oid, false)?;
        if !ok {
            blocked = true;
            continue;
        }
        if !idx.is_null() && sift_pdl_xmin_pending(idx.cast(), snap) != 0 {
            blocked = true;
        }
        let mut cand = BtreeCand::default();
        if !idx.is_null()
            && lookup_btree_candidate(r, snap, idx.cast(), &mut cand)?
            && (best.idx.is_null() || cand.score > best.score)
        {
            if !best.idx.is_null() {
                sift_pdl_pg_index_close(best.idx.cast(), PDL_ACCESS_SHARE_LOCK)?;
            }
            best = cand;
        } else if !idx.is_null() {
            sift_pdl_pg_index_close(idx.cast(), PDL_ACCESS_SHARE_LOCK)?;
        }
    }
    list_free_pg(oids.cast())?;
    if best.idx.is_null() && (blocked || rel_nblocks(r.heap[1].cast()) > DERIVED_LOOKUP_HEAP_PAGES)
    {
        *status = if blocked {
            PDL_LOOKUP_BUSY
        } else {
            PDL_LOOKUP_PROBE
        };
        return Ok(ptr::null_mut());
    }
    let probe = pack_lookup_probe(&best, cx, size)?;
    if !best.idx.is_null() {
        sift_pdl_pg_index_close(best.idx.cast(), PDL_NO_LOCK)?;
    }
    Ok(probe)
}
pub(crate) fn derived_lookup_open_probe_rs(
    c: *mut CDerivedListCache,
    probe_raw: *const LookupProbeHdr,
) -> Result<(), SiftError> {
    unsafe {
        let probe = &*probe_raw;
        if probe.index == 0 {
            return Ok(());
        }
        let ptrs = cache_ptrs(c.cast());
        let bf = &mut *ptrs[5].cast::<BtreeFields>();
        bf.btree = sift_pdl_pg_index_open(
            u64::from(probe.index),
            PDL_ACCESS_SHARE_LOCK,
            u64::from(true),
        )?
        .cast();
        bf.btree_mask = probe.mask;
        bf.nprobe = probe.nkeys;
        let dyn_arr = ptrs[6].cast::<i8>();
        let sk_base = ptrs[7].cast::<u8>();
        let sk_stride = sift_pdl_scan_key_size();
        let mut args = (probe_raw.cast::<u8>().add(size_of::<LookupProbeHdr>())).cast_mut();
        let dyn_arr_s = sift_pg_base::guard::opt_slice_mut(dyn_arr, probe.nkeys as usize);
        for i in 0..(probe.nkeys as usize) {
            let key = &probe.keys[i];
            let arg = if key.dynamic < 0 {
                let dr = sift_pdl_pg_datum_restore(args.cast())?;
                args = dr.0.cast();
                dr.1
            } else {
                0
            };
            dyn_arr_s[i] = key.dynamic;
            sift_pdl_pg_scan_key_entry_initialize(
                0,
                i64::from(key.att),
                (sk_base.add(i * sk_stride)).cast(),
                u64::from(key.subtype),
                u64::from(key.collation),
                u64::from(key.proc),
                arg,
            )?;
        }
        Ok(())
    }
}
#[repr(C)]
pub(crate) struct ProbeLoopArg {
    kind: i32,
    c: *mut CDerivedListCache,
    key: *const CPdlLookupKey,
    e: *mut CPdlLookupEntry,
}
pub(crate) fn owner_probe_scan_cb(raw: *mut ProbeLoopArg) {
    pg_call(|| {
        let arg = unsafe { &mut *raw };
        let c = arg.c;
        let ptrs = cache_ptrs(c.cast());
        let (bf, ef, r) = unsafe {
            (
                &*ptrs[5].cast::<BtreeFields>(),
                &*ptrs[9].cast::<ExecFields>(),
                &*(&raw const (*c).r).cast::<CPdlListLookupResolved>(),
            )
        };
        let lscan_p = ptrs[8].cast::<*mut c_void>();
        let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch((*c).scan_cx) };
        sift_pdl_pg_index_rescan(i64::from(bf.nprobe), unsafe { *lscan_p }, ptrs[7])?;
        let atts = [r.lk_attr, r.key[0], r.key[1]];
        let (key, out_e) = unsafe { (&*arg.key, &mut *arg.e) };
        loop {
            let nx = sift_pdl_pg_index_getnext_slot(unsafe { *lscan_p }, ef.slot.cast())?;
            if nx == 0 {
                break;
            }
            let mut km = true;
            for k in 0..3 {
                if atts[k] != 0
                    && (bf.btree_mask & (1u32 << (k as u32))) == 0
                    && !slot_col_matches(ef.slot, atts[k], key.p[k], key.len[k])?
                {
                    km = false;
                    break;
                }
            }
            if !km {
                continue;
            }
            if !lookup_qual_fits(c, ef.slot.cast())? {
                out_e.invalid = true;
                break;
            }
            if lookup_qual_exec(ef)? {
                lookup_add(c, ef.slot.cast(), out_e)?;
                if out_e.invalid {
                    break;
                }
            }
        }
        sift_pdl_pg_exec_clear_tuple(ef.slot.cast())?;
        if out_e.invalid {
            sift_pdl_pg_index_endscan(unsafe { *lscan_p })?;
            unsafe { *lscan_p = ptr::null_mut() };
        }
        drop(_mcxt);
        Ok(())
    });
}
/* ---- C-ABI Exports ---- */
pub unsafe fn sift_derived_cache_probe(
    c: *mut CDerivedListCache,
    key: *const CPdlLookupKey,
    scratch: *mut CPdlLookupEntry,
) -> *mut CPdlLookupEntry {
    unsafe {
        pg_call_val(|| {
            let e = sift_rs_lookup_find_entry(c.cast(), key.cast());
            let ptrs = cache_ptrs(c.cast());
            let bf = &*ptrs[5].cast::<BtreeFields>();
            if !e.is_null() || bf.btree.is_null() {
                return Ok(e.cast());
            }
            *scratch = CPdlLookupEntry::default();
            let c_ref = &*c;
            mcxt_reset(c_ref.scratch_cx)?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(c_ref.scratch_cx);
            let dyn_arr = ptrs[6].cast::<i8>();
            let sk_base = ptrs[7].cast::<u8>();
            let sk_stride = sift_pdl_scan_key_size();
            let kv = &*key;
            for (i, &dk) in (sift_pg_base::guard::opt_slice(dyn_arr, bf.nprobe.max(0) as usize))
                .iter()
                .enumerate()
            {
                if dk >= 0 {
                    let k = dk as usize;
                    let ct =
                        sift_pdl_pg_cstring_to_text_with_len(kv.p[k].cast(), u64::from(kv.len[k]))?;
                    sift_pdl_scan_argument((sk_base.add(i * sk_stride)).cast(), ct as usize);
                }
            }
            drop(_mcxt);
            let lscan_p = ptrs[8].cast::<*mut c_void>();
            if (*lscan_p).is_null() {
                let _mcxt2 = sift_pg_base::pg::PgMcxtGuard::switch(c_ref.scan_cx);
                let r = &*(&raw const c_ref.r).cast::<CPdlListLookupResolved>();
                let bs = sift_pdl_pg_index_beginscan(
                    i64::from(bf.nprobe),
                    r.heap[1].cast(),
                    bf.btree.cast(),
                    c_ref.snap.cast(),
                )?;
                *lscan_p = bs;
                drop(_mcxt2);
            }
            let mut arg = ProbeLoopArg {
                kind: 1,
                c,
                key,
                e: scratch,
            };
            run_in_owner_ctx(c, (&raw mut arg).cast())?;
            if (*scratch).invalid {
                return Ok(scratch);
            }
            let ins = sift_rs_lookup_cache_key_insert(c.cast(), key.cast(), scratch.cast());
            Ok(if ins.is_null() { scratch } else { ins.cast() })
        })
    }
}
