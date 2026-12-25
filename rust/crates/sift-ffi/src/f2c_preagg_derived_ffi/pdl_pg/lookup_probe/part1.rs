//! Split submodule of `pdl_pg::lookup_probe`.

use super::*;

pub(super) fn lookup_btree_key(
    r: &CPdlListLookupResolved,
    idx: *mut c_void,
    col: usize,
) -> Result<i8, SiftError> {
    let att = unsafe { *(qa(0, idx, ptr::null(), 16) as *const i16).add(col) };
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
    let opfamily = unsafe { *(qa(0, idx, ptr::null(), 19) as *const u32).add(col) };
    let coll = unsafe { *(qa(0, idx, ptr::null(), 18) as *const u32).add(col) };
    let opcintype = unsafe { *(qa(0, idx, ptr::null(), 20) as *const u32).add(col) };
    let om = opfamily_call(9, opfamily, PDL_TEXTOID, PDL_TEXTOID, PDL_BTEQUAL_STRAT)?;
    if om == 0 {
        return Ok(-1);
    }
    let oc = call_b(1, &[], &[om], &[5, 10])?;
    if oc.u[0] as u32 != PDL_F_TEXTEQ {
        return Ok(-1);
    }
    let det = call_b(1, &[], &[u64::from(coll)], &[5, 6])?;
    if det.u[0] == 0 {
        return Ok(-1);
    }
    for ltype in [opcintype, PDL_TEXTOID] {
        if opfamily_call(14, opfamily, ltype, PDL_TEXTOID, PDL_BTORDER_PROC)? == 0 {
            return Ok(-1);
        }
    }
    Ok(key)
}

pub(super) fn eval_lookup_btree(
    r: &CPdlListLookupResolved,
    idx: *mut c_void,
    cand: &mut BtreeCand,
) -> Result<bool, SiftError> {
    let nind = qa(0, idx, ptr::null(), 15) as c_int;
    let nprefix = (nind as usize).min(DERIVED_LOOKUP_MAX_KEYS);
    let mut keys = [-1i8; DERIVED_LOOKUP_MAX_KEYS];
    for (i, slot) in keys.iter_mut().take(nprefix).enumerate() {
        *slot = lookup_btree_key(r, idx, i)?;
    }
    let last_key = unsafe {
        crate::r3_f2_pc_ffi::lookup_dict_ffi::sift_rs_lookup_btree_last_key(
            keys.as_ptr(),
            nprefix as c_int,
        )
    };
    let partial = qb(1, idx, ptr::null(), 3) != 0;
    if last_key < 0 || (partial && r.qual.is_null()) {
        return Ok(false);
    }
    let want = if r.key[1] != 0 { 7u32 } else { 3u32 };
    *cand = BtreeCand {
        idx,
        ..BtreeCand::default()
    };
    let mut indexprs: *mut c_void = ptr::null_mut();
    let mut expr_idx = 0i32;
    let mut nconst = 0i32;
    for i in 0..nprefix {
        let a = unsafe { *(qa(0, idx, ptr::null(), 16) as *const i16).add(i) };
        let mut expr = ptr::null_mut();
        let k = keys[i];
        if a == 0 {
            if r.qual.is_null() || (i as i32) > last_key {
                break;
            }
            if indexprs.is_null() {
                let re = call_b(1, &[idx], &[], &[4, PDL_ANUM_INDPRS])?;
                indexprs = re.p[1];
            }
            expr = list_nth_ptr(indexprs, expr_idx);
            expr_idx += 1;
            let ec = call_b(1, &[expr], &[], &[3, 9])?;
            expr = ec.u[0] as *mut c_void;
            let fo = call_b(1, &[expr], &[], &[3, 10])?;
        }
        if k >= 0 && (cand.mask & (1u32 << (k as u32))) == 0 {
            let np = cand.nprobe as usize;
            cand.mask |= 1u32 << (k as u32);
            cand.dyn_k[np] = k;
            let coll = unsafe { *(qa(0, idx, ptr::null(), 18) as *const u32).add(i) };
            let ski = call_b(
                2,
                &[cand.sk[np].as_mut_ptr().cast()],
                &[
                    u64::from(PDL_TEXTOID),
                    u64::from(coll),
                    u64::from(PDL_F_TEXTEQ),
                    0,
                ],
                &[4, 7, 0, (i + 1) as i64],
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
                expr,
                r.qual,
                cand.sk[np].as_mut_ptr(),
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
    let mut scored = unsafe { core::mem::zeroed::<sift_f2_part::lookup_dict::BtreePrefixScore>() };
    let is_unique = (rel_indflags(idx) & 4) != 0;
    if !unsafe {
        crate::r3_f2_pc_ffi::lookup_dict_ffi::sift_rs_lookup_btree_score(
            cand.mask,
            want,
            is_unique,
            partial,
            nconst,
            nind,
            &mut scored,
        )
    } {
        return Ok(false);
    }
    if partial {
        let pr = call_a(5, &[idx], &[], &[8])?;
        let imp = call_a(5, &[pr.u[0] as *mut c_void, r.qual], &[], &[10])?;
        if imp.u[0] == 0 {
            return Ok(false);
        }
    }
    cand.score = scored.score;
    Ok(true)
}

#[repr(C)]
pub(super) struct BtreeEvalSub {
    kind: i32,
    matched: bool,
    r: *const CPdlListLookupResolved,
    idx: *mut c_void,
    cand: *mut BtreeCand,
}

pub(crate) fn subxact_eval_btree(arg: *mut c_void) {
    pg_call(|| {
        let ev = unsafe { &mut *arg.cast::<BtreeEvalSub>() };
        ev.matched = eval_lookup_btree(unsafe { &*ev.r }, ev.idx, unsafe { &mut *ev.cand })?;
        Ok(())
    });
}

pub(super) fn lookup_btree_candidate(
    r: &CPdlListLookupResolved,
    snap: *mut c_void,
    idx: *mut c_void,
    cand: &mut BtreeCand,
) -> Result<bool, SiftError> {
    if qb(1, idx, snap, 1) == 0 {
        return Ok(false);
    }
    if qb(1, idx, ptr::null(), 3) == 0 && qb(1, idx, ptr::null(), 4) != 0 {
        return eval_lookup_btree(r, idx, cand);
    }
    let mut ev = BtreeEvalSub {
        kind: 6,
        matched: false,
        r,
        idx,
        cand,
    };
    let sx = call_a(6, &[(&raw mut ev).cast()], &[PDL_SUBXACT_ROLLBACK], &[11])?;
    let e = sx.p[0];
    if e.is_null() {
        return Ok(ev.matched);
    }
    let code = qa(2, e, ptr::null(), 13) as i32;
    if !list_lookup_prepare_error_rs(code) {
        let ra = call_a(2, &[e], &[], &[9])?;
    }
    let fe = call_a(2, &[e], &[], &[12])?;
    Ok(false)
}

pub(super) fn pack_lookup_probe(
    cand: &BtreeCand,
    cx: *mut c_void,
    size_out: &mut usize,
) -> Result<*mut c_void, SiftError> {
    let mut bytes = size_of::<LookupProbeHdr>();
    let nprobe = cand.nprobe as usize;
    for i in 0..nprobe {
        if cand.dyn_k[i] < 0 {
            let mut sko = [0u64; 5];
            qb(1, cand.sk[i].as_ptr().cast(), sko.as_mut_ptr().cast(), 12);
            let de = call_b(
                2,
                &[],
                &[sko[4], 0, u64::from(cand.const_byval[i])],
                &[6, 6, i64::from(cand.const_len[i])],
            )?;
            bytes += de.u[0] as usize;
        }
    }
    let ma = call_c(7, &[cx], &[bytes as u64], &[6, 13])?;
    let probe = ma.u[0] as *mut LookupProbeHdr;
    *size_out = bytes;
    unsafe {
        (*probe).index = if !cand.idx.is_null() {
            rel_oid(cand.idx)
        } else {
            0
        };
        (*probe).mask = cand.mask;
        (*probe).nkeys = cand.nprobe;
    }
    let mut args = unsafe { probe.cast::<u8>().add(size_of::<LookupProbeHdr>()) };
    for i in 0..nprobe {
        let mut sko = [0u64; 5];
        qb(1, cand.sk[i].as_ptr().cast(), sko.as_mut_ptr().cast(), 12);
        unsafe {
            (*probe).keys[i] = LookupProbeKey {
                att: sko[0] as i16,
                dynamic: cand.dyn_k[i],
                _pad0: 0,
                subtype: sko[1] as u32,
                collation: sko[2] as u32,
                proc: sko[3] as u32,
            };
        }
        if cand.dyn_k[i] < 0 {
            let ds = call_b(
                2,
                &[args.cast()],
                &[sko[4], u64::from(cand.const_byval[i])],
                &[6, 7, i64::from(cand.const_len[i])],
            )?;
            args = ds.p[0].cast();
        }
    }
    Ok(probe.cast())
}

pub(crate) fn derived_lookup_plan_rs(
    r: &CPdlListLookupResolved,
    snap: *mut c_void,
    cx: *mut c_void,
    size: &mut usize,
    status: &mut c_int,
) -> Result<*mut c_void, SiftError> {
    let il = call_a(4, &[r.heap[1]], &[], &[0])?;
    let oids = il.u[0] as *mut c_void;
    let mut best = BtreeCand::default();
    let mut blocked = false;
    for i in 0..list_len(oids) {
        let oid = list_nth_oid(oids, i);
        let (ok, idx) = list_lookup_open_index_rs(oid, false)?;
        if !ok {
            blocked = true;
            continue;
        }
        if !idx.is_null() && qb(1, idx, snap, 2) != 0 {
            blocked = true;
        }
        let mut cand = BtreeCand::default();
        if !idx.is_null()
            && lookup_btree_candidate(r, snap, idx, &mut cand)?
            && (best.idx.is_null() || cand.score > best.score)
        {
            if !best.idx.is_null() {
                rel_close_op(3, best.idx, PDL_ACCESS_SHARE_LOCK)?;
            }
            best = cand;
        } else if !idx.is_null() {
            rel_close_op(3, idx, PDL_ACCESS_SHARE_LOCK)?;
        }
    }
    list_free_pg(oids)?;
    if best.idx.is_null() && (blocked || rel_nblocks(r.heap[1]) > DERIVED_LOOKUP_HEAP_PAGES) {
        *status = if blocked {
            PDL_LOOKUP_BUSY
        } else {
            PDL_LOOKUP_PROBE
        };
        return Ok(ptr::null_mut());
    }
    let probe = pack_lookup_probe(&best, cx, size)?;
    if !best.idx.is_null() {
        rel_close_op(3, best.idx, PDL_NO_LOCK)?;
    }
    Ok(probe)
}

pub(crate) fn derived_lookup_open_probe_rs(
    c: *mut CDerivedListCache,
    probe_raw: *const c_void,
) -> Result<(), SiftError> {
    let probe = unsafe { &*probe_raw.cast::<LookupProbeHdr>() };
    if probe.index == 0 {
        return Ok(());
    }
    let ptrs = cache_ptrs(c.cast());
    let bf = unsafe { &mut *ptrs[5].cast::<BtreeFields>() };
    bf.btree = rel_open_op(2, probe.index, PDL_ACCESS_SHARE_LOCK, true)?;
    bf.btree_mask = probe.mask;
    bf.nprobe = probe.nkeys;
    let dyn_arr = ptrs[6].cast::<i8>();
    let sk_base = ptrs[7].cast::<u8>();
    let sk_stride = qb(1, ptr::null(), ptr::null(), 15) as usize;
    let mut args = unsafe { probe_raw.cast::<u8>().add(size_of::<LookupProbeHdr>()) }.cast_mut();
    for i in 0..(probe.nkeys as usize) {
        let key = &probe.keys[i];
        let arg = if key.dynamic < 0 {
            let dr = call_b(2, &[args.cast()], &[], &[6, 8])?;
            args = dr.p[0].cast();
            dr.u[0]
        } else {
            0
        };
        unsafe { *dyn_arr.add(i) = key.dynamic };
        let ski = call_b(
            2,
            &[unsafe { sk_base.add(i * sk_stride) }.cast()],
            &[
                u64::from(key.subtype),
                u64::from(key.collation),
                u64::from(key.proc),
                arg,
            ],
            &[4, 7, 0, i64::from(key.att)],
        )?;
    }
    Ok(())
}

#[repr(C)]
pub(super) struct ProbeLoopArg {
    kind: i32,
    c: *mut CDerivedListCache,
    key: *const CPdlLookupKey,
    e: *mut CPdlLookupEntry,
}

pub(crate) fn owner_probe_scan_cb(raw: *mut c_void) {
    pg_call(|| {
        let arg = unsafe { &mut *raw.cast::<ProbeLoopArg>() };
        let c = arg.c;
        let ptrs = cache_ptrs(c.cast());
        let bf = unsafe { &*ptrs[5].cast::<BtreeFields>() };
        let ef = unsafe { &*ptrs[9].cast::<ExecFields>() };
        let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
        let lscan_p = ptrs[8].cast::<*mut c_void>();
        let old = mcxt_switch(unsafe { (*c).scan_cx })?;
        let rs = call_b(
            2,
            &[unsafe { *lscan_p }, ptrs[7]],
            &[],
            &[4, 4, i64::from(bf.nprobe)],
        )?;
        let atts = [r.lk_attr, r.key[0], r.key[1]];
        let key = unsafe { &*arg.key };
        let out_e = unsafe { &mut *arg.e };
        loop {
            let nx = call_b(2, &[unsafe { *lscan_p }, ef.slot], &[], &[4, 5])?;
            if nx.u[0] == 0 {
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
            if !lookup_qual_fits(c, ef.slot)? {
                out_e.invalid = true;
                break;
            }
            if lookup_qual_exec(ef)? {
                lookup_add(c, ef.slot, out_e)?;
                if out_e.invalid {
                    break;
                }
            }
        }
        let cl = call_b(2, &[ef.slot], &[], &[3, 5])?;
        if out_e.invalid {
            let es = call_b(2, &[unsafe { *lscan_p }], &[], &[4, 6])?;
            unsafe { *lscan_p = ptr::null_mut() };
        }
        mcxt_switch(old)?;
        Ok(())
    });
}

/* ---- C-ABI Exports ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_qual_direct(qual: *mut c_void) -> bool {
    derived_qual_direct_rs(qual)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_scan_lookup(c: *mut CDerivedListCache) -> bool {
    pg_call_val(|| derived_scan_lookup_rs(c))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lookup_plan(
    r: *const CPdlListLookupResolved,
    snap: *mut c_void,
    cx: *mut c_void,
    size: *mut usize,
    status: *mut c_int,
) -> *mut c_void {
    pg_call_val(|| {
        derived_lookup_plan_rs(unsafe { &*r }, snap, cx, unsafe { &mut *size }, unsafe {
            &mut *status
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_lookup_open_probe(
    c: *mut CDerivedListCache,
    probe: *const c_void,
) {
    pg_call(|| derived_lookup_open_probe_rs(c, probe));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_cache_probe(
    c: *mut CDerivedListCache,
    key: *const CPdlLookupKey,
    scratch: *mut CPdlLookupEntry,
) -> *mut CPdlLookupEntry {
    pg_call_val(|| {
        let e = unsafe { sift_rs_lookup_find_entry(c.cast(), key.cast()) };
        let ptrs = cache_ptrs(c.cast());
        let bf = unsafe { &*ptrs[5].cast::<BtreeFields>() };
        if !e.is_null() || bf.btree.is_null() {
            return Ok(e.cast());
        }
        unsafe { *scratch = CPdlLookupEntry::default() };
        mcxt_reset(unsafe { (*c).scratch_cx })?;
        let old = mcxt_switch(unsafe { (*c).scratch_cx })?;
        let dyn_arr = ptrs[6].cast::<i8>();
        let sk_base = ptrs[7].cast::<u8>();
        let sk_stride = qb(1, ptr::null(), ptr::null(), 15) as usize;
        let kv = unsafe { &*key };
        for i in 0..(bf.nprobe as usize) {
            let dk = unsafe { *dyn_arr.add(i) };
            if dk >= 0 {
                let k = dk as usize;
                let ct = call_b(
                    2,
                    &[kv.p[k].cast_mut().cast()],
                    &[u64::from(kv.len[k])],
                    &[3, 9],
                )?;
                qb(
                    1,
                    unsafe { sk_base.add(i * sk_stride) }.cast(),
                    ct.u[0] as *const c_void,
                    13,
                );
            }
        }
        mcxt_switch(old)?;
        let lscan_p = ptrs[8].cast::<*mut c_void>();
        if unsafe { (*lscan_p).is_null() } {
            let old2 = mcxt_switch(unsafe { (*c).scan_cx })?;
            let r = unsafe { &*(&raw const (*c).r).cast::<CPdlListLookupResolved>() };
            let bs = call_b(
                2,
                &[r.heap[1], bf.btree, unsafe { (*c).snap }],
                &[],
                &[4, 3, i64::from(bf.nprobe)],
            )?;
            unsafe { *lscan_p = bs.p[3] };
            mcxt_switch(old2)?;
        }
        let mut arg = ProbeLoopArg {
            kind: 1,
            c,
            key,
            e: scratch,
        };
        run_in_owner_ctx(c, (&raw mut arg).cast())?;
        if unsafe { (*scratch).invalid } {
            return Ok(scratch);
        }
        let ins = unsafe { sift_rs_lookup_cache_key_insert(c.cast(), key.cast(), scratch.cast()) };
        Ok(if ins.is_null() { scratch } else { ins.cast() })
    })
}
