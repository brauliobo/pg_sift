use super::*;
pub(crate) unsafe fn sift_rs_f2a_cow_write_pck2(
    arg: *mut CowOverlayState,
    out: *mut crate::cube::abi::SiftScopeWriteC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let p = &*arg;
        if p.changed.is_empty() {
            return crate::status_of(
                err,
                sift_f2a_scope_stream_range(out, ptr::from_ref(&p.sec), 0, p.sec.len),
            );
        }
        if p.h.nblocks == 0 {
            if !p.edits.is_null() {
                if (*p.edits).nmembers > 0 {
                    return crate::status_of(err, sift_rs_f2a_pck2_write_pairs(out, p.edits));
                }
            }
            let hsz = size_of::<SiftPairCkptV2HdrC>() as u64;
            let hdr = SiftPairCkptV2HdrC {
                magic: SIFT_PAIR_CKPT_V2_MAGIC,
                version: SIFT_PAIR_CKPT_V2_VER,
                flags: SIFT_PCK2_EXACT,
                nmembers: 0,
                npairs: 0,
                nblocks: 0,
                blocks_off: hsz,
                data_off: hsz,
            };
            crate::try_status!(crate::status_of(
                err,
                sift_f2a_scope_write(out, ptr::from_ref(&hdr).cast(), hsz)
            ));
            return crate::status_of(err, sift_f2a_scope_write_pad(out));
        }
        let mut pool = [0u64; 184];
        let mcxt = sift_host_current_mcxt();
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_scpool_init(pool.as_mut_ptr().cast(), mcxt, SIFT_SCOPE_POOL_INLINE)
        ));
        let mut stage = SiftPck2StageC::default_empty();
        let mut dec = CowBlockBuf::new();
        let mut raw = Vec::new();
        let mut blocks: *mut SiftPairBlockV2C = ptr::null_mut();
        let (mut nblocks, mut bcap, mut any_mult, mut delta_members) = (0u64, 0u64, false, 0i64);
        let (mut delta_pairs, mut ci) = (0i64, 0usize);
        let mut ek: Vec<i64> = Vec::new();
        let mut em: Vec<u64> = Vec::new();
        let mut status = SiftStatus::Ok;
        for b in 0..p.h.nblocks {
            status = sift_host_check_interrupts(err);
            if !status.is_ok() {
                break;
            }
            let mut blk = SiftPairBlockV2C::default();
            let mut next_blk = SiftPairBlockV2C::default();
            let has_next = b + 1 < p.h.nblocks;
            status = crate::status_of(err, pck2_read_block(&p.sec, &p.h, b, &mut blk));
            if !status.is_ok() {
                break;
            }
            if has_next {
                status = crate::status_of(err, pck2_read_block(&p.sec, &p.h, b + 1, &mut next_blk));
                if !status.is_ok() {
                    break;
                }
            }
            let mut ci_end = ci;
            while ci_end < p.changed.len()
                && (!has_next || p.changed[ci_end] < next_blk.first_member)
            {
                ci_end += 1;
            }
            if ci_end == ci {
                let mut out_blk = blk;
                out_blk.data_off = sift_f2a_scpool_len((pool.as_ptr()).cast());
                if blk.data_len > 0 {
                    status = crate::status_of(
                        err,
                        sift_f2a_scpool_append_section(
                            pool.as_mut_ptr().cast(),
                            ptr::from_ref(&p.sec).cast(),
                            p.h.data_off + blk.data_off,
                            u64::from(blk.data_len),
                        ),
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                if (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                    any_mult = true;
                }
                if nblocks == bcap {
                    bcap = if bcap == 0 { 16 } else { bcap * 2 };
                    blocks = repalloc_or_alloc(
                        blocks.cast(),
                        (bcap as usize) * size_of::<SiftPairBlockV2C>(),
                    )
                    .cast::<SiftPairBlockV2C>();
                }
                *blocks.add(nblocks as usize) = out_blk;
                nblocks += 1;
                continue;
            }
            status = crate::status_of(err, cow_decode_block(&p.sec, &p.h, b, &mut raw, &mut dec));
            if !status.is_ok() {
                break;
            }
            let (mut oi, mut cj) = (0usize, ci);
            let (mut new_mem, mut new_pairs) = (0u64, 0u64);
            while oi < (dec.nmembers as usize) || cj < ci_end {
                if oi < (dec.nmembers as usize) && (cj == ci_end || dec.members[oi] < p.changed[cj])
                {
                    let r0 = dec.run_off[oi] as usize;
                    let r1 = dec.run_off[oi + 1] as usize;
                    status = crate::status_of(
                        err,
                        cow_stage_emit_member(
                            &mut stage,
                            dec.members[oi],
                            &dec.keys[r0..r1],
                            &dec.mults[r0..r1],
                            pool.as_mut_ptr().cast(),
                            &mut blocks,
                            &mut nblocks,
                            &mut bcap,
                            &mut any_mult,
                            &mut new_mem,
                            &mut new_pairs,
                        ),
                    );
                    oi += 1;
                } else {
                    let replace = oi < (dec.nmembers as usize) && dec.members[oi] == p.changed[cj];
                    status = crate::status_of(
                        err,
                        cow_emit_edited_member(
                            p,
                            p.changed[cj],
                            &mut stage,
                            pool.as_mut_ptr().cast(),
                            &mut blocks,
                            &mut nblocks,
                            &mut bcap,
                            &mut any_mult,
                            &mut ek,
                            &mut em,
                            &mut new_mem,
                            &mut new_pairs,
                        ),
                    );
                    if replace {
                        oi += 1;
                    }
                    cj += 1;
                }
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                break;
            }
            status = crate::status_of(
                err,
                crate::f2::cube::pair_ckpt::pck2_stage_flush_pool(
                    &mut stage,
                    pool.as_mut_ptr().cast(),
                    &mut blocks,
                    &mut nblocks,
                    &mut bcap,
                    &mut any_mult,
                ),
            );
            if !status.is_ok() {
                break;
            }
            delta_members += (new_mem as i64) - i64::from(dec.nmembers);
            delta_pairs += (new_pairs as i64) - (dec.npairs as i64);
            ci = ci_end;
        }
        let final_members = ((p.h.nmembers as i64) + delta_members) as u64;
        let final_pairs = ((p.h.npairs as i64) + delta_pairs) as u64;
        crate::status_of(
            err,
            crate::f2::cube::pair_ckpt::pck2_finish_and_cleanup(
                status,
                out,
                final_members,
                final_pairs,
                any_mult,
                blocks,
                nblocks,
                stage.keys,
                stage.mults,
                pool.as_mut_ptr().cast(),
            ),
        )
    })
}
pub unsafe fn sift_rs_f2a_cow_materialize(
    arg: *mut CowOverlayState,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let p = &mut *arg.cast::<CowOverlayState>();
        if !p.has_mat {
            let oldcx = sift_f2a_mcxt_switch(p.mcxt);
            let st = crate::status_of(
                err,
                sift_f2a_scpool_init(
                    p.mat_pool.as_mut_ptr().cast(),
                    p.mcxt,
                    SIFT_SCOPE_POOL_INLINE,
                ),
            );
            if !st.is_ok() {
                sift_f2a_mcxt_switch(oldcx);
                return st;
            }
            let mut sw = [0u64; 11];
            sift_f2a_scpool_write_init((sw.as_mut_ptr()).cast(), p.mat_pool.as_mut_ptr().cast());
            let st = crate::status_of(
                err,
                sift_rs_f2a_cow_write_pck2(arg.cast(), sw.as_mut_ptr().cast()),
            );
            if !st.is_ok() {
                sift_f2a_mcxt_switch(oldcx);
                return st;
            }
            sift_f2a_scpool_section(p.mat_pool.as_ptr().cast(), &mut p.mat_sec);
            p.has_mat = true;
            sift_f2a_mcxt_switch(oldcx);
        }
        crate::status_of(err, sift_rs_f2a_pck2_pairmap(&p.mat_sec, out))
    })
}
pub(crate) unsafe fn sift_rs_f2a_cow_close(arg: *mut CowOverlayState) {
    unsafe {
        let mut p = Box::from_raw(arg);
        let mut eb = SiftErrBuf::default();
        if p.has_mat {
            let _ = crate::status_of(
                &mut eb,
                sift_f2a_scpool_close(p.mat_pool.as_mut_ptr().cast(), false),
            );
        }
        if !p.edits.is_null() {
            let _ = crate::status_of(&mut eb, sift_rs_f2a_spm_free(p.edits));
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_overlay_pairmap(
    s: *const SiftScopeSectionC,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null_mut();
        let (mut h, mut ok) = (SiftPairCkptV2HdrC::default(), false);
        let st = crate::status_of(err, sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok));
        if !st.is_ok() || !ok {
            return st;
        }
        let mut ch = if nchanged > 0 && !changed.is_null() {
            core::slice::from_raw_parts(changed, nchanged as usize).to_vec()
        } else {
            Vec::new()
        };
        ch.sort_unstable();
        ch.dedup();
        let mcxt = sift_host_current_mcxt();
        let repeat =
            (h.flags & SIFT_PCK2_MULT) != 0 || (!edits.is_null() && { sift_spm_has_repeat(edits) });
        let nkeys = hint_nkeys + if !edits.is_null() { (*edits).nkeys } else { 0 };
        let state = Box::new(CowOverlayState {
            mcxt,
            sec: *s,
            h,
            edits,
            changed: ch,
            cached_blk: u64::MAX,
            cblk: CowBlockBuf::new(),
            raw_buf: Vec::new(),
            cur_keys: Vec::new(),
            mat_pool: [0u64; 184],
            mat_sec: crate::f2::cube::empty_section(),
            has_mat: false,
        });
        let raw = Box::into_raw(state).cast();
        let st = crate::status_of(
            err,
            sift_f2a_cow_init_probe(raw, h.nmembers as u32, nkeys, h.npairs, repeat, out),
        );
        if !st.is_ok() {
            drop(Box::from_raw(raw.cast::<CowOverlayState>()));
        }
        st
    })
}
/* ---- Touched-key discovery & node entity collection ---- */
struct TouchedSet {
    seen: HashSet<i64>,
    status: SiftStatus,
    err: SiftErrBuf,
}
pub unsafe extern "C" fn sift_f2a_cow_touched_member_cb(
    pm: *const SiftScopePairMapC,
    m: i64,
    arg: *mut c_void,
) {
    unsafe {
        let ts = &mut *arg.cast::<TouchedSet>();
        if !ts.status.is_ok() {
            return;
        }
        let st = crate::f2::cube::pairmap::for_each_owner_key(pm, m, &mut ts.err, |kv| {
            ts.seen.insert(kv);
            SiftStatus::Ok
        });
        if !st.is_ok() {
            ts.status = st;
        }
    }
}
pub unsafe extern "C" fn sift_f2a_cow_add_key_cb(ctx: *mut c_void, _member: i64, key: i64) {
    let ts = unsafe { &mut *ctx.cast::<TouchedSet>() };
    ts.seen.insert(key);
}
unsafe fn collect_cow_touched_keys(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    err: *mut SiftErrBuf,
) -> Result<Vec<i64>, SiftStatus> {
    let mut ts = TouchedSet {
        seen: HashSet::with_capacity(64),
        status: SiftStatus::Ok,
        err: SiftErrBuf::default(),
    };
    let ts_ptr = ptr::from_mut(&mut ts).cast();
    let st = unsafe {
        let w = crate::status_of(
            &mut *err,
            sift_f2a_cow_walk_touched(pm, src, lo, hi, ts_ptr),
        );
        crate::status_of(
            err,
            crate::f2::cube::finish_cb_status(w, ts.status, &ts.err),
        )
    };
    if st.is_ok() {
        Ok(ts.seen.into_iter().collect())
    } else {
        Err(st)
    }
}
pub unsafe fn sift_rs_f2a_pck2_keys_touched(
    pm: *const SiftScopePairMapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    lo: u32,
    hi: u32,
    n: &mut u32,
    keys_out: &mut *mut i64,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *n = 0;
        if lo >= hi {
            *keys_out = palloc(size_of::<i64>(), false).cast::<i64>();
            return SiftStatus::Ok;
        }
        let mut keys =
            sift_pg_base::try_status!(value, collect_cow_touched_keys(pm, src, lo, hi, err));
        keys.sort_unstable();
        let out_p = palloc(keys.len().max(1) * size_of::<i64>(), false).cast::<i64>();
        sift_pg_base::guard::write_slice(out_p, keys.as_ref());
        *keys_out = out_p;
        *n = keys.len() as u32;
        SiftStatus::Ok
    })
}
struct NodeEntCtx {
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    ents: *mut *mut i64,
    n: *mut u32,
    cap: *mut u32,
    have_last: bool,
    last: i64,
    status: SiftStatus,
    err: SiftErrBuf,
}
pub unsafe extern "C" fn sift_f2a_cow_node_ent_cb(ctx: *mut c_void, member: i64, _key: i64) {
    unsafe {
        let c = &mut *ctx.cast::<NodeEntCtx>();
        if !c.status.is_ok() {
            return;
        }
        if c.have_last && c.last == member {
            return;
        }
        c.have_last = true;
        c.last = member;
        let mut has = false;
        let st = crate::status_of(
            &mut c.err,
            sift_rs_f2a_scope_node_has_member(c.old, c.nd, member, &mut has),
        );
        if !st.is_ok() {
            c.status = st;
            return;
        }
        if !has {
            return;
        }
        if *c.n == *c.cap {
            let new_cap = if *c.cap == 0 { 64 } else { *c.cap * 2 };
            *c.ents = repalloc_or_alloc((*c.ents).cast(), (new_cap as usize) * 8).cast::<i64>();
            *c.cap = new_cap;
        }
        *(*c.ents).add(*c.n as usize) = member;
        *c.n += 1;
    }
}
pub unsafe fn sift_rs_f2a_pck2_collect_node_ents(
    old: *const SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    pm: *const SiftScopePairMapC,
    ents: &mut *mut i64,
    n: &mut u32,
    cap: &mut u32,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let (ndr, pmr) = (&*nd, &*pm);
        let mut c = NodeEntCtx {
            old,
            nd,
            ents,
            n,
            cap,
            have_last: false,
            last: 0,
            status: SiftStatus::Ok,
            err: SiftErrBuf::default(),
        };
        let mut used_lazy = false;
        crate::try_status!(crate::status_of(
            &mut *err,
            sift_f2a_cow_probe_scan_range(
                pm,
                ndr.member_lo,
                ndr.member_hi,
                ptr::from_mut(&mut c).cast(),
                &mut used_lazy
            )
        ));
        if used_lazy {
            if !c.status.is_ok() {
                if !err.is_null() {
                    *err = c.err;
                }
                return c.status;
            }
            return SiftStatus::Ok;
        }
        for_each_member_span_in_range(pmr, ndr.member_lo, ndr.member_hi, err, |sp| {
            sift_f2a_cow_node_ent_cb(ptr::from_mut(&mut c).cast(), sp.id, 0);
            crate::status_of(
                err,
                crate::f2::cube::finish_cb_status(SiftStatus::Ok, c.status, &c.err),
            )
        })
    })
}
