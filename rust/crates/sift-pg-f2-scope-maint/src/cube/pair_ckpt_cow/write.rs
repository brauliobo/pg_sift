use super::*;
use crate::cube::abi::Section;
use crate::cube::abi::SiftScopePoolC;
use crate::cube::out::ScopeOut;
pub(crate) unsafe fn sift_rs_f2a_cow_write_pck2(
    arg: &mut CowOverlayState,
    out: &mut dyn ScopeOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &*arg;
        if p.changed.is_empty() {
            return sift_f2a_scope_stream_range(out, p.sec.get(), 0, p.sec.len());
        }
        if p.h.nblocks == 0 {
            if !p.edits.is_null() {
                if (&*p.edits).nmembers > 0 {
                    return sift_rs_f2a_pck2_write_pairs(out, &*p.edits);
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
            out.put(&hdr)?;
            return out.pad();
        }
        let mut pool = [0u64; 184];
        let mcxt = sift_host_current_mcxt();
        sift_f2a_scpool_init(pool.as_mut_ptr().cast(), sift_pg_base::pg::context(mcxt), SIFT_SCOPE_POOL_INLINE)?;
        let mut stage = SiftPck2StageC::default_empty();
        let mut dec = CowBlockBuf::new();
        let mut raw = Vec::new();
        let mut blocks: *mut SiftPairBlockV2C = ptr::null_mut();
        let (mut nblocks, mut bcap, mut any_mult, mut delta_members) = (0u64, 0u64, false, 0i64);
        let (mut delta_pairs, mut ci) = (0i64, 0usize);
        let mut ek: Vec<i64> = Vec::new();
        let mut em: Vec<u64> = Vec::new();
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for b in 0..p.h.nblocks {
            status = sift_pg_base::pg::check_interrupts();
            if !status.is_ok() {
                break;
            }
            let mut blk = SiftPairBlockV2C::default();
            let mut next_blk = SiftPairBlockV2C::default();
            let has_next = b + 1 < p.h.nblocks;
            status = pck2_read_block(p.sec.get(), &p.h, b, &mut blk);
            if !status.is_ok() {
                break;
            }
            if has_next {
                status = pck2_read_block(p.sec.get(), &p.h, b + 1, &mut next_blk);
                if !status.is_ok() {
                    break;
                }
            }
            let ci_end = if !has_next {
                p.changed.len()
            } else {
                ci + p.changed[ci..].iter().take_while(|&&m| m < next_blk.first_member).count()
            };
            if ci_end == ci {
                let mut out_blk = blk;
                out_blk.data_off = (*(pool.as_ptr()).cast::<crate::cube::abi::SiftScopePoolC>()).len;
                if blk.data_len > 0 {
                    status = sift_f2a_scpool_append_section(
                        &mut (*pool.as_mut_ptr().cast::<crate::cube::abi::SiftScopePoolC>()),
                        p.sec.get(),
                        p.h.data_off + blk.data_off,
                        u64::from(blk.data_len),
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
                    blocks = crate::cube::common::regrow_in(
                        core::ptr::null_mut(),
                        blocks.cast(),
                        (bcap as usize) * size_of::<SiftPairBlockV2C>(),
                    )
                    .cast::<SiftPairBlockV2C>();
                }
                blocks.add(nblocks as usize).write(out_blk);
                nblocks += 1;
                continue;
            }
            status = cow_decode_block(p.sec.get(), &p.h, b, &mut raw, &mut dec);
            if !status.is_ok() {
                break;
            }
            let (mut oi, mut cj) = (0usize, ci);
            let (mut new_mem, mut new_pairs) = (0u64, 0u64);
            while oi < (dec.nmembers as usize) || cj < ci_end {
                if oi < (dec.nmembers as usize) && (cj == ci_end || dec.members[oi] < p.changed[cj]) {
                    let r0 = dec.run_off[oi] as usize;
                    let r1 = dec.run_off[oi + 1] as usize;
                    status = cow_stage_emit_member(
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
                    );
                    oi += 1;
                } else {
                    let replace = oi < (dec.nmembers as usize) && dec.members[oi] == p.changed[cj];
                    status = cow_emit_edited_member(
                        p,
                        p.changed[cj],
                        &mut stage,
                        &mut *pool.as_mut_ptr().cast(),
                        &mut blocks,
                        &mut nblocks,
                        &mut bcap,
                        &mut any_mult,
                        &mut ek,
                        &mut em,
                        &mut new_mem,
                        &mut new_pairs,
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
            status = crate::cube::pair_ckpt::sift_rs_f2a_pck2_stage_flush(
                &mut stage,
                &mut *pool.as_mut_ptr().cast(),
                &mut blocks,
                &mut nblocks,
                &mut bcap,
                &mut any_mult,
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
        )
    }
}
pub unsafe fn sift_rs_f2a_cow_materialize(
    arg: *mut CowOverlayState,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = &mut *arg.cast::<CowOverlayState>();
        if !p.has_mat {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(p.mcxt);
            let st = sift_f2a_scpool_init(
                p.mat_pool.as_mut_ptr().cast(),
                sift_pg_base::pg::context(p.mcxt),
                SIFT_SCOPE_POOL_INLINE,
            );
            if !st.is_ok() {
                drop(_mcxt);
                return st;
            }
            let st = sift_rs_f2a_cow_write_pck2(&mut *arg, &mut *p.mat_pool.as_mut_ptr().cast::<SiftScopePoolC>());
            if !st.is_ok() {
                drop(_mcxt);
                return st;
            }
            p.mat_sec.set(sift_f2a_scpool_section(p.mat_pool.as_ptr().cast()));
            p.has_mat = true;
            drop(_mcxt);
        }
        sift_rs_f2a_pck2_pairmap(p.mat_sec.get(), out)
    }
}
pub(crate) unsafe fn sift_rs_f2a_cow_close(arg: *mut CowOverlayState) {
    unsafe {
        if !arg.is_null() && !(&*arg).owner.is_null() {
            sift_pg_base::pg::externs::sift_rs_owned_drop((&*arg).owner);
        }
    }
}
pub(crate) unsafe fn sift_rs_f2a_pck2_overlay_pairmap(
    s: Section<'_>,
    edits: *mut SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    hint_nkeys: u32,
    out: *mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        let (mut h, mut ok) = (SiftPairCkptV2HdrC::default(), false);
        let st = sift_rs_f2a_pck2_read_hdr(s, &mut h, &mut ok);
        if !st.is_ok() || !ok {
            return st;
        }
        let mut ch = if nchanged > 0 && !changed.is_null() {
            sift_pg_base::guard::opt_slice(changed, nchanged as usize).to_vec()
        } else {
            Vec::new()
        };
        ch.sort_unstable();
        ch.dedup();
        let mcxt = sift_host_current_mcxt();
        let repeat = (h.flags & SIFT_PCK2_MULT) != 0 || (!edits.is_null() && { sift_spm_has_repeat(&*edits) });
        let nkeys = hint_nkeys + if !edits.is_null() { (&*edits).nkeys } else { 0 };
        let sec = SiftScopeSectionC::default();
        sec.set(s);
        let state = CowOverlayState {
            owner: ptr::null_mut(),
            mcxt,
            sec,
            h,
            edits,
            changed: ch,
            cached_blk: u64::MAX,
            cblk: CowBlockBuf::new(),
            raw_buf: Vec::new(),
            cur_keys: Vec::new(),
            mat_pool: [0u64; 184],
            mat_sec: SiftScopeSectionC::default(),
            has_mat: false,
        };
        let (raw, owner) = sift_pg_base::pg::mcxt::pg_own_box(mcxt, state)?;
        (&mut *raw).owner = owner;
        let st = sift_f2a_cow_init_probe(raw.cast(), h.nmembers as u32, nkeys, h.npairs, repeat, out);
        if !st.is_ok() {
            sift_pg_base::pg::externs::sift_rs_owned_drop(owner);
        }
        st
    }
}
/* ---- Touched-key discovery & node entity collection ---- */
pub unsafe fn sift_rs_f2a_pck2_collect_node_ents(
    old: &SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    pm: &SiftScopePairMapC,
    ents: &mut *mut i64,
    n: &mut u32,
    cap: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut last = None;
        let mut add = |member: i64| {
            if last.replace(member) == Some(member) {
                return Ok(());
            }
            let mut has = false;
            sift_rs_f2a_scope_node_has_member(old, nd, member, &mut has)?;
            if !has {
                return Ok(());
            }
            if *n == *cap {
                let new_cap = if *cap == 0 { 64 } else { *cap * 2 };
                *ents = crate::cube::common::regrow_in(core::ptr::null_mut(), (*ents).cast(), (new_cap as usize) * 8)
                    .cast::<i64>();
                *cap = new_cap;
            }
            (*ents).add(*n as usize).write(member);
            *n += 1;
            Ok(())
        };
        let probe = (&*pm).probe.cast::<crate::cube::abi::SiftScopePairProbeC>().as_ref();
        match probe.filter(|pr| pr.lazy_keys).and_then(|pr| Some((pr.scan_range?, pr.arg))) {
            Some((scan, arg)) => scan(arg, nd.member_lo, nd.member_hi, &mut |member, _| add(member)),
            None => for_each_member_span_in_range(&*pm, nd.member_lo, nd.member_hi, |sp| add(sp.id)),
        }
    }
}
