use super::*;

/// Probe callback for `Pck2OverlayProbe.write_pck2`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_write_pck2(
    arg: *mut c_void,
    out: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is valid.
    let p = unsafe { &*arg.cast::<CowOverlayState>() };
    if p.changed.is_empty() {
        // SAFETY: copies untouched checkpoint verbatim.
        return unsafe {
            sift_f2a_scope_stream_range(
                out,
                ptr::from_ref(&p.sec).cast::<c_void>(),
                0,
                p.sec.len,
                err,
            )
        };
    }
    if p.h.nblocks == 0 {
        if !p.edits.is_null() {
            // SAFETY: `p.edits` is non-null.
            if unsafe { (*p.edits).nmembers } > 0 {
                // SAFETY: writes directly from `edits`.
                return unsafe { sift_rs_f2a_pck2_write_pairs(out, p.edits, err) };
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
        // SAFETY: writes empty header and pads.
        crate::try_status!(unsafe {
            sift_f2a_scope_write(out, ptr::from_ref(&hdr).cast::<c_void>(), hsz, err)
        });
        // SAFETY: pads output.
        return unsafe { sift_f2a_scope_write_pad(out, err) };
    }

    let mut pool = [0u64; 184];
    // SAFETY: gets current memory context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    // SAFETY: initializes pool.
    crate::try_status!(unsafe {
        sift_f2a_scpool_init(
            pool.as_mut_ptr().cast::<c_void>(),
            mcxt,
            SIFT_SCOPE_POOL_INLINE,
            err,
        )
    });

    let mut stage = SiftPck2StageC::default_empty();
    let mut dec = CowBlockBuf::new();
    let mut raw = Vec::new();
    let mut blocks: *mut SiftPairBlockV2C = ptr::null_mut();
    let mut nblocks = 0u64;
    let mut bcap = 0u64;
    let mut any_mult = false;
    let mut delta_members = 0i64;
    let mut delta_pairs = 0i64;
    let mut ci = 0usize;
    let mut ek: Vec<i64> = Vec::new();
    let mut em: Vec<u64> = Vec::new();
    let mut status = SiftStatus::Ok;

    for b in 0..p.h.nblocks {
        // SAFETY: checks interrupts.
        status = unsafe { sift_host_check_interrupts(err) };
        if !status.is_ok() {
            break;
        }
        let mut blk = SiftPairBlockV2C::default();
        let mut next_blk = SiftPairBlockV2C::default();
        let has_next = b + 1 < p.h.nblocks;
        // SAFETY: reads block `b`.
        status = unsafe { pck2_read_block(&p.sec, &p.h, b, &mut blk, err) };
        if !status.is_ok() {
            break;
        }
        if has_next {
            // SAFETY: reads block `b + 1`.
            status = unsafe { pck2_read_block(&p.sec, &p.h, b + 1, &mut next_blk, err) };
            if !status.is_ok() {
                break;
            }
        }
        let mut ci_end = ci;
        while ci_end < p.changed.len() && (!has_next || p.changed[ci_end] < next_blk.first_member) {
            ci_end += 1;
        }
        if ci_end == ci {
            // Untouched block: copy raw encoded bytes verbatim.
            let mut out_blk = blk;
            // SAFETY: reads current pool length.
            out_blk.data_off = unsafe { sift_f2a_scpool_len(pool.as_ptr().cast::<c_void>()) };
            if blk.data_len > 0 {
                // SAFETY: streams raw block bytes into `pool`.
                status = unsafe {
                    sift_f2a_scpool_append_section(
                        pool.as_mut_ptr().cast::<c_void>(),
                        ptr::from_ref(&p.sec).cast::<c_void>(),
                        p.h.data_off + blk.data_off,
                        u64::from(blk.data_len),
                        err,
                    )
                };
                if !status.is_ok() {
                    break;
                }
            }
            if (blk.flags & SIFT_PCK2_BLK_HAS_MULT) != 0 {
                any_mult = true;
            }
            // SAFETY: pushes `out_blk` to `blocks`.
            unsafe {
                if nblocks == bcap {
                    bcap = if bcap == 0 { 16 } else { bcap * 2 };
                    blocks = repalloc_or_alloc(
                        blocks.cast::<c_void>(),
                        (bcap as usize) * size_of::<SiftPairBlockV2C>(),
                    )
                    .cast::<SiftPairBlockV2C>();
                }
                *blocks.add(nblocks as usize) = out_blk;
                nblocks += 1;
            }
            continue;
        }

        // SAFETY: decodes touched block `b`.
        status = unsafe { cow_decode_block(&p.sec, &p.h, b, &mut raw, &mut dec, err) };
        if !status.is_ok() {
            break;
        }
        let mut oi = 0usize;
        let mut cj = ci;
        let mut new_mem = 0u64;
        let mut new_pairs = 0u64;
        while oi < (dec.nmembers as usize) || cj < ci_end {
            if oi < (dec.nmembers as usize) && (cj == ci_end || dec.members[oi] < p.changed[cj]) {
                let r0 = dec.run_off[oi] as usize;
                let r1 = dec.run_off[oi + 1] as usize;
                // SAFETY: emits unchanged member.
                status = unsafe {
                    cow_stage_emit_member(
                        &mut stage,
                        dec.members[oi],
                        &dec.keys[r0..r1],
                        &dec.mults[r0..r1],
                        pool.as_mut_ptr().cast::<c_void>(),
                        &mut blocks,
                        &mut nblocks,
                        &mut bcap,
                        &mut any_mult,
                        &mut new_mem,
                        &mut new_pairs,
                        err,
                    )
                };
                oi += 1;
            } else {
                let replace = oi < (dec.nmembers as usize) && dec.members[oi] == p.changed[cj];
                // SAFETY: emits edited or newly inserted member.
                status = unsafe {
                    cow_emit_edited_member(
                        p,
                        p.changed[cj],
                        &mut stage,
                        pool.as_mut_ptr().cast::<c_void>(),
                        &mut blocks,
                        &mut nblocks,
                        &mut bcap,
                        &mut any_mult,
                        &mut ek,
                        &mut em,
                        &mut new_mem,
                        &mut new_pairs,
                        err,
                    )
                };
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
        // SAFETY: flushes staged block for touched range.
        status = unsafe {
            crate::f2a_cube_ffi::pair_ckpt::pck2_stage_flush_pool(
                &mut stage,
                pool.as_mut_ptr().cast::<c_void>(),
                &mut blocks,
                &mut nblocks,
                &mut bcap,
                &mut any_mult,
                err,
            )
        };
        if !status.is_ok() {
            break;
        }
        delta_members += (new_mem as i64) - i64::from(dec.nmembers);
        delta_pairs += (new_pairs as i64) - (dec.npairs as i64);
        ci = ci_end;
    }

    let final_members = ((p.h.nmembers as i64) + delta_members) as u64;
    let final_pairs = ((p.h.npairs as i64) + delta_pairs) as u64;
    // SAFETY: writes assembled checkpoint and frees temporary buffers/pool.
    unsafe {
        crate::f2a_cube_ffi::pair_ckpt::pck2_finish_and_cleanup(
            status,
            out,
            final_members,
            final_pairs,
            any_mult,
            blocks,
            nblocks,
            stage.keys,
            stage.mults,
            pool.as_mut_ptr().cast::<c_void>(),
            err,
        )
    }
}

/// Probe callback for `Pck2OverlayProbe.materialize`.
///
/// # Safety
/// `arg` and `out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_cow_materialize(
    arg: *mut c_void,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `arg` is valid.
    let p = unsafe { &mut *arg.cast::<CowOverlayState>() };
    if !p.has_mat {
        // SAFETY: switches into `p.mcxt`.
        let oldcx = unsafe { sift_f2a_mcxt_switch(p.mcxt) };
        // SAFETY: initializes materialized pool.
        let st = unsafe {
            sift_f2a_scpool_init(
                p.mat_pool.as_mut_ptr().cast::<c_void>(),
                p.mcxt,
                SIFT_SCOPE_POOL_INLINE,
                err,
            )
        };
        if !st.is_ok() {
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(oldcx) };
            return st;
        }
        let mut sw = [0u64; 11];
        // SAFETY: sets up writer targeting `p.mat_pool`.
        unsafe {
            sift_f2a_scpool_write_init(
                sw.as_mut_ptr().cast::<c_void>(),
                p.mat_pool.as_mut_ptr().cast::<c_void>(),
            );
        }
        // SAFETY: writes CoW checkpoint into `p.mat_pool`.
        let st = unsafe { sift_rs_f2a_cow_write_pck2(arg, sw.as_mut_ptr().cast::<c_void>(), err) };
        if !st.is_ok() {
            // SAFETY: restores context.
            unsafe { sift_f2a_mcxt_switch(oldcx) };
            return st;
        }
        // SAFETY: captures section view and restores context.
        unsafe {
            sift_f2a_scpool_section(p.mat_pool.as_ptr().cast::<c_void>(), &mut p.mat_sec);
            p.has_mat = true;
            sift_f2a_mcxt_switch(oldcx);
        }
    }
    // SAFETY: opens pairmap over materialized section.
    unsafe { sift_rs_f2a_pck2_pairmap(&p.mat_sec, out, err) }
}

/// Probe callback for `Pck2OverlayProbe.close`.
///
/// # Safety
/// `arg` must be a `Box<CowOverlayState>` pointer.
pub unsafe extern "C" fn sift_rs_f2a_cow_close(arg: *mut c_void) {
    // SAFETY: reclaims ownership of boxed `CowOverlayState`.
    let mut p = unsafe { Box::from_raw(arg.cast::<CowOverlayState>()) };
    let mut eb = SiftErrBuf::zeroed();
    if p.has_mat {
        // SAFETY: closes materialized pool.
        let _ = unsafe {
            sift_f2a_scpool_close(p.mat_pool.as_mut_ptr().cast::<c_void>(), false, &mut eb)
        };
    }
    if !p.edits.is_null() {
        // SAFETY: frees `edits` pairmap.
        let _ = unsafe { sift_rs_f2a_spm_free(p.edits, &mut eb) };
    }
}

/// FFI entrypoint for `sift_pck2_overlay_pairmap`.
///
/// # Safety
/// `s`, `changed` (for `nchanged`), and `out` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2a_pck2_overlay_pairmap(
    s: *const SiftScopeSectionC,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `out` is valid.
    unsafe { *out = ptr::null_mut() };
    let mut h = SiftPairCkptV2HdrC::default();
    let mut ok = false;
    // SAFETY: reads header.
    let st = unsafe { sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok, err) };
    if !st.is_ok() || !ok {
        return st;
    }
    let mut ch = if nchanged > 0 && !changed.is_null() {
        // SAFETY: `changed` has `nchanged` entries.
        unsafe { core::slice::from_raw_parts(changed, nchanged as usize) }.to_vec()
    } else {
        Vec::new()
    };
    ch.sort_unstable();
    ch.dedup();
    // SAFETY: gets current context.
    let mcxt = unsafe { sift_host_current_mcxt() };
    let repeat = (h.flags & SIFT_PCK2_MULT) != 0
        || (!edits.is_null() && {
            // SAFETY: `edits` is non-null.
            unsafe { sift_spm_has_repeat(edits) }
        });
    let nkeys = hint_nkeys
        + if !edits.is_null() {
            // SAFETY: `edits` is non-null.
            unsafe { (*edits).nkeys }
        } else {
            0
        };
    let state = Box::new(CowOverlayState {
        mcxt,
        // SAFETY: `s` is valid.
        sec: unsafe { *s },
        h,
        edits,
        changed: ch,
        cached_blk: u64::MAX,
        cblk: CowBlockBuf::new(),
        raw_buf: Vec::new(),
        cur_keys: Vec::new(),
        mat_pool: [0u64; 184],
        mat_sec: crate::f2a_cube_ffi::empty_section(),
        has_mat: false,
    });
    let raw = Box::into_raw(state).cast::<c_void>();
    // SAFETY: constructs `SiftScopePairMap` + `SiftScopePairProbe` in PG context.
    let st = unsafe {
        sift_f2a_cow_init_probe(raw, h.nmembers as u32, nkeys, h.npairs, repeat, out, err)
    };
    if !st.is_ok() {
        // SAFETY: drops leaked state on OOM.
        unsafe { drop(Box::from_raw(raw.cast::<CowOverlayState>())) };
    }
    st
}

/* ---- Touched-key discovery & node entity collection ---- */

struct TouchedSet {
    seen: HashSet<i64>,
    status: SiftStatus,
    err: SiftErrBuf,
}

/// Callback invoked by `sift_pck2_walk_touched` for a single member.
///
/// # Safety
/// `pm` and `arg` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2a_cow_touched_member_cb(
    pm: *const SiftScopePairMapC,
    m: i64,
    arg: *mut c_void,
) {
    // SAFETY: `arg` and `pm` are valid.
    let ts = unsafe { &mut *arg.cast::<TouchedSet>() };
    if !ts.status.is_ok() {
        return;
    }
    // SAFETY: records all owner keys of `m` in `ts.seen`.
    let st = unsafe {
        crate::f2a_cube_ffi::pairmap::for_each_owner_key(pm, m, &mut ts.err, |kv| {
            ts.seen.insert(kv);
            SiftStatus::Ok
        })
    };
    if !st.is_ok() {
        ts.status = st;
    }
}

/// Scan callback for `cow_touched_fallback_cb`.
///
/// # Safety
/// `ctx` must point to a `TouchedSet`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2a_cow_add_key_cb(ctx: *mut c_void, _member: i64, key: i64) {
    // SAFETY: `ctx` is valid.
    let ts = unsafe { &mut *ctx.cast::<TouchedSet>() };
    ts.seen.insert(key);
}

unsafe fn collect_cow_touched_keys(
    pm: *const SiftScopePairMapC,
    src: *const c_void,
    lo: u32,
    hi: u32,
    err: *mut SiftErrBuf,
) -> Result<Vec<i64>, SiftStatus> {
    let mut ts = TouchedSet {
        seen: HashSet::with_capacity(64),
        status: SiftStatus::Ok,
        err: SiftErrBuf::zeroed(),
    };
    let ts_ptr = ptr::from_mut(&mut ts).cast::<c_void>();
    // SAFETY: walks touched granules via `sift_pck2_walk_touched` and validates callback status.
    let st = unsafe {
        let w = sift_f2a_cow_walk_touched(pm, src, lo, hi, ts_ptr, err);
        crate::f2a_cube_ffi::finish_cb_status(w, ts.status, &ts.err, err)
    };
    if st.is_ok() {
        Ok(ts.seen.into_iter().collect())
    } else {
        Err(st)
    }
}

/// FFI entrypoint for `sift_pck2_keys_touched`.
///
/// # Safety
/// `pm`, `src`, `n`, and `keys_out` must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_keys_touched(
    pm: *const SiftScopePairMapC,
    src: *const c_void,
    lo: u32,
    hi: u32,
    n: *mut u32,
    keys_out: *mut *mut i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `n` is valid.
    unsafe { *n = 0 };
    if lo >= hi {
        // SAFETY: allocates 1-element sentinel array (matching C).
        unsafe { *keys_out = palloc(size_of::<i64>(), false).cast::<i64>() };
        return SiftStatus::Ok;
    }
    // SAFETY: walks touched granules in `[lo, hi)` and collects keys.
    let mut keys = match unsafe { collect_cow_touched_keys(pm, src, lo, hi, err) } {
        Ok(v) => v,
        Err(st) => return st,
    };
    keys.sort_unstable();
    // SAFETY: allocates PG-owned sorted key array.
    let out_p = unsafe { palloc(keys.len().max(1) * size_of::<i64>(), false) }.cast::<i64>();
    if !keys.is_empty() {
        // SAFETY: copies keys into `out_p`.
        unsafe { ptr::copy_nonoverlapping(keys.as_ptr(), out_p, keys.len()) };
    }
    // SAFETY: writes outputs.
    unsafe {
        *keys_out = out_p;
        *n = keys.len() as u32;
    }
    SiftStatus::Ok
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

/// Callback invoked for each candidate member during `sift_pck2_collect_node_ents`.
///
/// # Safety
/// `ctx` must point to a valid `NodeEntCtx`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2a_cow_node_ent_cb(ctx: *mut c_void, member: i64, _key: i64) {
    // SAFETY: `ctx` is valid.
    let c = unsafe { &mut *ctx.cast::<NodeEntCtx>() };
    if !c.status.is_ok() {
        return;
    }
    if c.have_last && c.last == member {
        return;
    }
    c.have_last = true;
    c.last = member;
    let mut has = false;
    // SAFETY: checks whether node contains `member`.
    let st =
        unsafe { sift_rs_f2a_scope_node_has_member(c.old, c.nd, member, &mut has, &mut c.err) };
    if !st.is_ok() {
        c.status = st;
        return;
    }
    if !has {
        return;
    }
    // SAFETY: appends `member` to `*c.ents`.
    unsafe {
        if *c.n == *c.cap {
            let new_cap = if *c.cap == 0 { 64 } else { *c.cap * 2 };
            *c.ents =
                repalloc_or_alloc((*c.ents).cast::<c_void>(), (new_cap as usize) * 8).cast::<i64>();
            *c.cap = new_cap;
        }
        *(*c.ents).add(*c.n as usize) = member;
        *c.n += 1;
    }
}

/// FFI entrypoint for `sift_pck2_collect_node_ents`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_f2a_pck2_collect_node_ents(
    old: *const SiftScopeMetaC,
    nd: *const SiftScopeL1NodeC,
    pm: *const SiftScopePairMapC,
    ents: *mut *mut i64,
    n: *mut u32,
    cap: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `nd` and `pm` are valid.
    let (ndr, pmr) = unsafe { (&*nd, &*pm) };
    let mut c = NodeEntCtx {
        old,
        nd,
        ents,
        n,
        cap,
        have_last: false,
        last: 0,
        status: SiftStatus::Ok,
        err: SiftErrBuf::zeroed(),
    };
    let mut used_lazy = false;
    // SAFETY: uses `pm->probe->scan_range` if `lazy_keys`.
    crate::try_status!(unsafe {
        sift_f2a_cow_probe_scan_range(
            pm,
            ndr.member_lo,
            ndr.member_hi,
            ptr::from_mut(&mut c).cast::<c_void>(),
            &mut used_lazy,
            err,
        )
    });
    if used_lazy {
        if !c.status.is_ok() {
            if !err.is_null() {
                // SAFETY: propagates callback error.
                unsafe { *err = c.err };
            }
            return c.status;
        }
        return SiftStatus::Ok;
    }
    // SAFETY: walks members in `[ndr.member_lo, ndr.member_hi]` and invokes node collector.
    unsafe {
        for_each_member_span_in_range(pmr, ndr.member_lo, ndr.member_hi, err, |sp| {
            // SAFETY: invokes node entity collector callback.
            sift_f2a_cow_node_ent_cb(ptr::from_mut(&mut c).cast::<c_void>(), sp.id, 0);
            crate::f2a_cube_ffi::finish_cb_status(SiftStatus::Ok, c.status, &c.err, err)
        })
    }
}
