//! Live C-ABI cutover replacing `src/core/f2/manifest/tierdir.c`.
//!
//! O(k log N) copy-on-write B+tree editor for Format 2.4 tiered part refs,
//! backed by `sift-f2-manifest::tierdir` page codecs & validators and
//! `CAbiHost` for zero extra disk reads/writes.

use core::cmp::Ordering;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_abi::HostRel;
use sift_f2_manifest::tierdir::{
    TierDirPage, apply_tier_compat_flags, check_tier_refs, expire_tier_ref, format_tier_interior,
    format_tier_leaf, merge_tier_leaf_ops, read_tier_page, tier_grace_us, tier_int_route,
};
use sift_f2_manifest::wire::{
    SIFT_TIER_DELETE_PENDING, SIFT_TIER_OBJ_V2, SIFT_TIERDIR_CAP, SIFT_TIERDIR_INT_CAP,
    SIFT_TIERDIR_TREE_HEIGHT, SiftColMetaPageData, SiftTierDirKey, SiftTierPartRef,
};
use sift_f2_wire::page::BLCKSZ;
use sift_host::{BlockNo, RelHandle, SiftError};

use crate::c_host::CAbiHost;
use crate::f2_fsm_manifest_ffi::manifest_aux::sift_rs_tierdir_find;
use crate::f2_fsm_manifest_ffi::mf_io::{
    CSiftManifestEdit, MfChange, MfCreated, MfTree, sift_mf_pg_max_standby_delay,
    write_image_inner, write_pages_inner,
};
use crate::f2_fsm_manifest_ffi::mf_rt_aux::new_gen_inner;
use crate::f2_fsm_manifest_ffi::pg_io::sift_f2_pg_now_us;

use super::{INVALID_BLOCK_NUMBER, corrupt_err};

const SIFT_TIER_MAX_REFS: u32 = 16_777_216;

#[derive(Copy, Clone)]
struct TierOp {
    part_gen: u64,
    is_drop: bool,
    tref: SiftTierPartRef,
}

/// Direct C-ABI export replacing `sift_tier_grace_us`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_tier_grace_us() -> i64 {
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    tier_grace_us(unsafe { sift_mf_pg_max_standby_delay() })
}

pub(crate) fn apply_tier_inner(meta: &mut SiftColMetaPageData, ch: &MfChange) {
    meta.tier_dir_blk = ch.tier_dir_blk;
    meta.ntier_parts = ch.ntier_parts;
    meta.tier_dir_gen = ch.tier_dir_gen;
    apply_tier_compat_flags(
        &mut meta.common.compat_flags,
        &mut meta.common.format_minor,
        ch.ntier_parts,
        ch.tier_has_v2,
    );
}

fn int_route(keys: &[SiftTierDirKey], pgen: u64) -> usize {
    tier_int_route(keys, pgen)
}

fn merge_leaf_ops(refs: &[SiftTierPartRef], ops: &[TierOp]) -> (Vec<SiftTierPartRef>, bool) {
    let tuples: Vec<(u64, bool, SiftTierPartRef)> = ops
        .iter()
        .map(|o| (o.part_gen, o.is_drop, o.tref))
        .collect();
    merge_tier_leaf_ops(refs, &tuples)
}

struct TierEditCtx<'a> {
    rel: *mut c_void,
    t: &'a mut MfTree,
    ch: &'a mut MfChange,
    created: &'a mut MfCreated,
    version: u64,
    pgen: u64,
    created_start: usize,
    root_shrank: bool,
}

impl TierEditCtx<'_> {
    fn rel_handle(&self) -> RelHandle {
        RelHandle::from_raw(self.rel.cast::<HostRel>().cast())
    }

    unsafe fn edit_gen(&mut self) -> Result<u64, SiftError> {
        if self.pgen == 0 {
            self.pgen = new_gen_inner(self.rel, 1)?;
        }
        Ok(self.pgen)
    }

    unsafe fn add_old(&mut self, blk: u32) -> Result<(), SiftError> {
        self.ch.old.push(blk);
        Ok(())
    }

    unsafe fn alloc_blks(&mut self, n: usize) -> Result<Vec<u32>, SiftError> {
        let mut blks = Vec::with_capacity(n);
        for _ in 0..n {
            blks.push(self.created.alloc_page(self.rel)?);
        }
        Ok(blks)
    }

    unsafe fn read_page(
        &mut self,
        blk: u32,
        expected_level: Option<u16>,
        max_gen: u64,
        is_root: bool,
        parent: Option<&SiftTierDirKey>,
    ) -> Result<TierDirPage, SiftError> {
        let host = CAbiHost;
        let page = read_tier_page(
            &host,
            self.rel_handle(),
            BlockNo::new(blk),
            expected_level,
            max_gen,
            is_root,
            parent,
        )?;
        self.t.state.pages_read += 1;
        Ok(page)
    }

    unsafe fn write_tier_pages<T>(
        &mut self,
        items: &[T],
        cap_per_page: usize,
        mut format_page: impl FnMut(
            &mut [u8; BLCKSZ],
            u64,
            u64,
            &[T],
            u32,
        ) -> Result<SiftTierDirKey, SiftError>,
    ) -> Result<Vec<SiftTierDirKey>, SiftError> {
        let n = items.len();
        let npages = n.div_ceil(cap_per_page);
        let per = n.div_ceil(npages);
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pgen = unsafe { self.edit_gen()? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let blks = unsafe { self.alloc_blks(npages)? };
        let mut imgs = vec![0u8; npages * BLCKSZ];
        let mut keys = Vec::with_capacity(npages);
        for (i, page_buf) in imgs
            .as_chunks_mut::<BLCKSZ>()
            .0
            .iter_mut()
            .enumerate()
            .take(npages)
        {
            let from = i * per;
            let cnt = per.min(n - from);
            keys.push(format_page(
                page_buf,
                pgen,
                self.version,
                &items[from..from + cnt],
                blks[i],
            )?);
        }
        write_pages_inner(self.rel, &blks, &imgs)?;
        Ok(keys)
    }

    unsafe fn write_leaf_pages(
        &mut self,
        refs: &[SiftTierPartRef],
    ) -> Result<Vec<SiftTierDirKey>, SiftError> {
        // SAFETY: forwards to `write_tier_pages`.
        unsafe {
            self.write_tier_pages(
                refs,
                SIFT_TIERDIR_CAP,
                |page_buf, pgen, ver, slice_refs, blk| {
                    format_tier_leaf(page_buf, pgen, ver, slice_refs)?;
                    Ok(SiftTierDirKey {
                        min_gen: slice_refs[0].part_gen,
                        max_gen: slice_refs[slice_refs.len() - 1].part_gen,
                        child_blk: blk,
                        nrefs: slice_refs.len() as u32,
                    })
                },
            )
        }
    }

    unsafe fn write_int_pages(
        &mut self,
        level: u16,
        children: &[SiftTierDirKey],
    ) -> Result<Vec<SiftTierDirKey>, SiftError> {
        // SAFETY: forwards to `write_tier_pages`.
        unsafe {
            self.write_tier_pages(
                children,
                SIFT_TIERDIR_INT_CAP,
                |page_buf, pgen, ver, slice_kids, blk| {
                    format_tier_interior(page_buf, pgen, ver, level, slice_kids)?;
                    let sum: u32 = slice_kids.iter().map(|k| k.nrefs).sum();
                    Ok(SiftTierDirKey {
                        min_gen: slice_kids[0].min_gen,
                        max_gen: slice_kids[slice_kids.len() - 1].max_gen,
                        child_blk: blk,
                        nrefs: sum,
                    })
                },
            )
        }
    }

    unsafe fn edit_node(
        &mut self,
        blk: u32,
        expected_level: Option<u16>,
        max_gen: u64,
        is_root: bool,
        parent: Option<&SiftTierDirKey>,
        ops: &[TierOp],
    ) -> Result<(Vec<SiftTierDirKey>, u16, bool), SiftError> {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let page = unsafe { self.read_page(blk, expected_level, max_gen, is_root, parent)? };
        match page {
            TierDirPage::Leaf { refs, .. } => {
                let (merged, changed) = merge_leaf_ops(&refs, ops);
                if !changed {
                    let k = SiftTierDirKey {
                        min_gen: refs[0].part_gen,
                        max_gen: refs[refs.len() - 1].part_gen,
                        child_blk: blk,
                        nrefs: refs.len() as u32,
                    };
                    return Ok((vec![k], 0, false));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { self.add_old(blk)? };
                if merged.is_empty() {
                    Ok((Vec::new(), 0, true))
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let ks = unsafe { self.write_leaf_pages(&merged)? };
                    Ok((ks, 0, true))
                }
            }
            TierDirPage::Interior { hdr, keys } => {
                let level = hdr.level;
                let tier_dir_gen = hdr.tier_dir_gen;
                let nrefs = hdr.nrefs;
                let nc = keys.len();
                let mut nk: Vec<SiftTierDirKey> = Vec::with_capacity(nc + ops.len() + 1);
                let mut any_changed = false;
                let mut oi = 0usize;
                let mut i = 0usize;
                while i < nc {
                    let lo = oi;
                    while oi < ops.len() && int_route(&keys, ops[oi].part_gen) == i {
                        oi += 1;
                    }
                    if lo == oi {
                        nk.push(keys[i]);
                    } else if level == 1
                        && i + 1 < nc
                        && (oi == ops.len() || int_route(&keys, ops[oi].part_gen) > i + 1)
                    {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let lp = unsafe {
                            self.read_page(
                                keys[i].child_blk,
                                Some(0),
                                tier_dir_gen,
                                false,
                                Some(&keys[i]),
                            )?
                        };
                        let TierDirPage::Leaf { refs: lrefs, .. } = lp else {
                            return Err(corrupt_err("Expected leaf tier directory page."));
                        };
                        let (mut merged, lchg) = merge_leaf_ops(&lrefs, &ops[lo..oi]);
                        if !lchg {
                            nk.push(keys[i]);
                        } else {
                            any_changed = true;
                            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                            unsafe { self.add_old(keys[i].child_blk)? };
                            if !merged.is_empty()
                                && merged.len() <= SIFT_TIERDIR_CAP / 4
                                && merged.len() + keys[i + 1].nrefs as usize <= SIFT_TIERDIR_CAP
                            {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let rp = unsafe {
                                    self.read_page(
                                        keys[i + 1].child_blk,
                                        Some(0),
                                        tier_dir_gen,
                                        false,
                                        Some(&keys[i + 1]),
                                    )?
                                };
                                let TierDirPage::Leaf { refs: rrefs, .. } = rp else {
                                    return Err(corrupt_err("Expected leaf tier directory page."));
                                };
                                merged.extend_from_slice(&rrefs);
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                unsafe { self.add_old(keys[i + 1].child_blk)? };
                                i += 1;
                            }
                            if !merged.is_empty() {
                                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                                let ck = unsafe { self.write_leaf_pages(&merged)? };
                                nk.extend(ck);
                            }
                        }
                    } else {
                        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                        let (ck, _, cchg) = unsafe {
                            self.edit_node(
                                keys[i].child_blk,
                                Some(level - 1),
                                tier_dir_gen,
                                false,
                                Some(&keys[i]),
                                &ops[lo..oi],
                            )?
                        };
                        any_changed |= cchg;
                        nk.extend(ck);
                    }
                    i += 1;
                }
                if !any_changed {
                    let k = SiftTierDirKey {
                        min_gen: keys[0].min_gen,
                        max_gen: keys[nc - 1].max_gen,
                        child_blk: blk,
                        nrefs,
                    };
                    return Ok((vec![k], level, false));
                }
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                unsafe { self.add_old(blk)? };
                if nk.is_empty() {
                    Ok((Vec::new(), level, true))
                } else if is_root && nk.len() == 1 {
                    self.root_shrank = true;
                    Ok((vec![nk[0]], level - 1, true))
                } else {
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    let ks = unsafe { self.write_int_pages(level, &nk)? };
                    Ok((ks, level, true))
                }
            }
        }
    }

    unsafe fn restamp_promoted_root(
        &mut self,
        old_blk: u32,
        expected_level: u16,
        max_gen: u64,
        key: &SiftTierDirKey,
    ) -> Result<u32, SiftError> {
        let p =
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            unsafe { self.read_page(old_blk, Some(expected_level), max_gen, false, Some(key))? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let pgen = unsafe { self.edit_gen()? };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let new_blk = unsafe { self.alloc_blks(1)? }[0];
        let mut img = [0u8; BLCKSZ];
        match p {
            TierDirPage::Leaf { refs, .. } => {
                format_tier_leaf(&mut img, pgen, self.version, &refs)?;
            }
            TierDirPage::Interior { hdr, keys } => {
                format_tier_interior(&mut img, pgen, self.version, hdr.level, &keys)?;
            }
        }
        write_image_inner(self.rel, new_blk, &img)?;
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe { self.add_old(old_blk)? };
        Ok(new_blk)
    }
}

unsafe fn find_tier_one(
    rel: *mut c_void,
    t: &mut MfTree,
    meta: *const SiftColMetaPageData,
    part_gen: u64,
    out_ref: *mut SiftTierPartRef,
) -> Result<bool, SiftError> {
    let mut found = false;
    let mut pages = 0i32;
    crate::guard::host_try(|eb| {
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        unsafe {
            sift_rs_tierdir_find(
                rel.cast::<HostRel>(),
                meta,
                part_gen,
                out_ref,
                &mut found,
                &mut pages,
                eb,
            )
        }
    })?;
    t.state.pages_read += pages;
    Ok(found)
}

unsafe fn prepare_tier_ops(
    rel: *mut c_void,
    t: &mut MfTree,
    meta: &SiftColMetaPageData,
    set_tier: *const SiftTierPartRef,
    nset_in: c_int,
    drop_tier_gens: *const u64,
    ndrop_in: c_int,
    expire_gens: &[u64],
) -> Result<Vec<TierOp>, SiftError> {
    if meta.tier_dir_blk == INVALID_BLOCK_NUMBER && meta.ntier_parts != 0 {
        return Err(corrupt_err(format!(
            "The metapage counts {} parts in object storage and names no tier directory.",
            meta.ntier_parts
        )));
    }
    if meta.tier_dir_blk != INVALID_BLOCK_NUMBER
        && (meta.ntier_parts == 0 || meta.ntier_parts > SIFT_TIER_MAX_REFS)
    {
        return Err(corrupt_err(format!(
            "The metapage counts {} parts in object storage.",
            meta.ntier_parts
        )));
    }
    let nset = nset_in.max(0) as usize;
    let ndrop = ndrop_in.max(0) as usize;
    let mut set: Vec<SiftTierPartRef> = Vec::with_capacity(nset + expire_gens.len());
    if nset > 0 {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        set.extend_from_slice(unsafe { slice::from_raw_parts(set_tier, nset) });
    }
    // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
    let now = unsafe { sift_f2_pg_now_us() };
    let grace = sift_tier_grace_us();
    for &g in expire_gens {
        let mut live = SiftTierPartRef::default();
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let found = unsafe { find_tier_one(rel, t, meta, g, &mut live)? };
        if !found || (live.flags & SIFT_TIER_DELETE_PENDING) != 0 {
            return Err(corrupt_err(format!(
                "Part {g} is in object storage and the tier directory has no live ref for it."
            )));
        }
        set.push(expire_tier_ref(&live, now, grace));
    }
    let mut drops: Vec<u64> = if ndrop > 0 {
        // SAFETY: caller guarantees pointer is valid and aligned for the slice length.
        unsafe { slice::from_raw_parts(drop_tier_gens, ndrop) }.to_vec()
    } else {
        Vec::new()
    };
    let mut why: Option<&'static str> = None;
    if !drops.is_empty() {
        drops.sort_unstable();
        for i in 1..drops.len() {
            if drops[i - 1] == drops[i] {
                why = Some("a ref is added twice or a ref that is dropped is not there");
                break;
            }
        }
    }
    if why.is_none() && !set.is_empty() {
        set.sort_unstable_by_key(|r| r.part_gen);
        for i in 1..set.len() {
            if set[i - 1].part_gen == set[i].part_gen {
                why = Some("a ref is added twice or a ref that is dropped is not there");
                break;
            }
        }
        if why.is_none() && check_tier_refs(&set).is_err() {
            why = Some("a ref in the tier directory edit is invalid");
        }
    }
    if why.is_none() {
        for &g in &drops {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { find_tier_one(rel, t, meta, g, ptr::null_mut())? } {
                why = Some("a ref is added twice or a ref that is dropped is not there");
                break;
            }
        }
    }
    if why.is_none()
        && u64::from(meta.ntier_parts) + (set.len() as u64) > u64::from(SIFT_TIER_MAX_REFS)
    {
        let mut added = 0u64;
        for r in &set {
            // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
            if !unsafe { find_tier_one(rel, t, meta, r.part_gen, ptr::null_mut())? } {
                added += 1;
            }
        }
        if u64::from(meta.ntier_parts) - (drops.len() as u64) + added
            > u64::from(SIFT_TIER_MAX_REFS)
        {
            why = Some("the directory would hold too many refs");
        }
    }
    if let Some(w) = why {
        return Err(SiftError::InvalidParam {
            msg: format!("the edit of the tier directory is not valid: {w}"),
        });
    }
    let mut ops = Vec::with_capacity(set.len() + drops.len());
    let mut di = 0usize;
    let mut si = 0usize;
    while di < drops.len() || si < set.len() {
        if si == set.len() || (di < drops.len() && drops[di] < set[si].part_gen) {
            ops.push(TierOp {
                part_gen: drops[di],
                is_drop: true,
                tref: SiftTierPartRef::default(),
            });
            di += 1;
        } else if di < drops.len() && drops[di] == set[si].part_gen {
            di += 1;
            ops.push(TierOp {
                part_gen: set[si].part_gen,
                is_drop: false,
                tref: set[si],
            });
            si += 1;
        } else {
            ops.push(TierOp {
                part_gen: set[si].part_gen,
                is_drop: false,
                tref: set[si],
            });
            si += 1;
        }
    }
    let _ = Ordering::Equal;
    Ok(ops)
}

pub(crate) fn build_tier_inner(
    rel: *mut c_void,
    t: &mut MfTree,
    ch: &mut MfChange,
    e: &CSiftManifestEdit,
    expire_gens: &[u64],
    created: &mut MfCreated,
) -> Result<(), SiftError> {
    if e.nset_tier <= 0 && e.ndrop_tier <= 0 && expire_gens.is_empty() {
        return Ok(());
    }
    let meta = t.meta.clone();
    let ops = unsafe {
        prepare_tier_ops(
            rel,
            t,
            &meta,
            e.set_tier,
            e.nset_tier,
            e.drop_tier_gens,
            e.ndrop_tier,
            expire_gens,
        )?
    };
    let created_start = created.blks.len();
    let mut ctx = TierEditCtx {
        rel,
        t,
        ch,
        created,
        version: meta.manifest_version + 1,
        pgen: 0,
        created_start,
        root_shrank: false,
    };
    let mut top: Vec<SiftTierDirKey> = Vec::new();
    let mut top_level: u16 = 0;
    let mut changed = false;
    if !ops.is_empty() {
        if meta.tier_dir_blk == INVALID_BLOCK_NUMBER {
            let refs: Vec<SiftTierPartRef> = ops.iter().map(|o| o.tref).collect();
            top = unsafe { ctx.write_leaf_pages(&refs)? };
            top_level = 0;
            changed = true;
        } else {
            let (ks, lvl, chg) = unsafe {
                ctx.edit_node(meta.tier_dir_blk, None, meta.tier_dir_gen, true, None, &ops)?
            };
            top = ks;
            top_level = lvl;
            changed = chg;
        }
        while changed && top.len() > 1 {
            top_level += 1;
            if top_level > SIFT_TIERDIR_TREE_HEIGHT {
                return Err(corrupt_err(format!(
                    "The tier directory exceeded max depth {SIFT_TIERDIR_TREE_HEIGHT}."
                )));
            }
            top = unsafe { ctx.write_int_pages(top_level, &top)? };
        }
    }
    if changed {
        let has_v2 = ops
            .iter()
            .any(|o| !o.is_drop && (o.tref.flags & SIFT_TIER_OBJ_V2) != 0);
        let mut root_blk = INVALID_BLOCK_NUMBER;
        if !top.is_empty() {
            root_blk = top[0].child_blk;
            while ctx.root_shrank && top_level > 0 {
                let g = unsafe { ctx.edit_gen()? };
                let p =
                    unsafe { ctx.read_page(root_blk, Some(top_level), g, false, Some(&top[0]))? };
                let TierDirPage::Interior { keys, .. } = p else {
                    break;
                };
                if keys.len() != 1 {
                    break;
                }
                unsafe { ctx.add_old(root_blk)? };
                top[0] = keys[0];
                root_blk = top[0].child_blk;
                top_level -= 1;
            }
            if !ctx.created.blks[ctx.created_start..].contains(&root_blk) {
                root_blk = unsafe {
                    ctx.restamp_promoted_root(root_blk, top_level, meta.tier_dir_gen, &top[0])?
                };
            }
        }
        let ntier_parts = if top.is_empty() { 0 } else { top[0].nrefs };
        let dir_gen = unsafe { ctx.edit_gen()? };
        ctx.ch.set_tier = true;
        ctx.ch.tier_has_v2 = has_v2;
        ctx.ch.tier_dir_blk = root_blk;
        ctx.ch.ntier_parts = ntier_parts;
        ctx.ch.tier_dir_gen = dir_gen;
    }
    let _ = (SIFT_TIERDIR_CAP, SIFT_TIERDIR_INT_CAP);
    Ok(())
}
