use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_limit_get;
use crate::distinct::fused_spill::RsFusedSpill;
use crate::distinct::key::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::group::abi::{CAggFusedGroup, CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::dist_tiered::{DIST_TIER_ACTIVE, DIST_TIER_IDLE, group_dist_live_bytes};
use crate::group::summary::group_dist_note_peak;
use crate::leaf::dist::FusedSpill;
use crate::leaf::dist_rows::{GroupSlots, group_dist_put_slot_prefix};
use crate::spill::group::SetIndex;
use core::ffi::c_void;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::{McxtOps, McxtRef};
const SIFT_TIER_EMPTY: u32 = 0;
const SIFT_TIER_INLINE: u32 = 1;
use crate::consts::SIFT_TIER_TAG_MASK;
const SIFT_TIER_NAN_BIT: u64 = 0x8;
const SIFT_TIER_CNT_SHIFT: u32 = 4;
#[inline]
fn tiered_tag(acc: &Acc) -> u32 {
    ((acc.n as u64) & SIFT_TIER_TAG_MASK) as u32
}
pub fn sift_r3_dt_tiered_add_nan(acc: &mut Acc) {
    acc.n = ((acc.n as u64) | SIFT_TIER_NAN_BIT) as i64;
}
pub fn sift_r3_dt_tiered_try_inline(acc: &mut Acc, val: u64) -> bool {
    let w = acc.n as u64;
    let tag = (w & SIFT_TIER_TAG_MASK) as u32;
    if tag == SIFT_TIER_EMPTY {
        acc.v0 = val;
        acc.n = ((w & SIFT_TIER_NAN_BIT) | u64::from(SIFT_TIER_INLINE) | (1u64 << SIFT_TIER_CNT_SHIFT)) as i64;
        return true;
    }
    if tag == SIFT_TIER_INLINE {
        let cnt = ((w >> SIFT_TIER_CNT_SHIFT) & 0xF) as u32;
        if acc.v0 == val || (cnt >= 2 && acc.v1 as u64 == val) {
            return true;
        }
        if cnt == 3 {
            return acc.aux as u64 == val;
        }
        if cnt == 1 {
            acc.v1 = val as i64;
        } else {
            acc.aux = val as i64;
        }
        acc.n = ((w & !0xF0u64) | (u64::from(cnt + 1) << SIFT_TIER_CNT_SHIFT)) as i64;
        return true;
    }
    false
}
struct DrainCtx<'a> {
    g: &'a CSiftAggGroup,
    set: &'a CAggSet,
    by_gid: Option<&'a GroupSlots<'a>>,
    fg: &'a CAggFusedGroup,
}

fn add_count(set: &CAggSet, slots: Option<&GroupSlots<'_>>, gid: u32, offset: usize, n: u64) {
    unsafe {
        let base = if set.nk == 0 {
            set.plain.cast::<u8>()
        } else if let Some(slots) = slots {
            set.ht.state_ptr(slots.slot(&set.ht, gid))
        } else {
            set.ht.state_ptr_at(gid)
        };
        let acc = &mut *base.add(offset).cast::<Acc>();
        acc.v0 = acc.v0.wrapping_add(n);
    }
}
unsafe extern "C" fn fused_finish_cb(arg: *mut c_void, gid: u32, _val: u64, mut mask: u64) {
    sift_pg_base::ffi_catch_keep!((), {
        unsafe {
            let c = &*arg.cast::<DrainCtx<'_>>();
            while mask != 0 {
                let bit = mask.trailing_zeros() as usize;
                mask &= mask - 1;
                let agg_i = c.fg.aggs[bit] as usize;
                add_count(c.set, c.by_gid, gid, *c.g.off.add(agg_i) as usize, 1);
            }
        }
    })
}
pub(crate) fn with_fused_spill(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    f: i32,
    avail_override: Option<u64>,
    write: impl FnOnce(&mut CSiftAggGroup, &mut RsFusedSpill) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = set.get(g);
        let slot = set.dstate.fused_spill.add(f as usize);
        let mut spill = if let Some(spill) = (*slot).take() {
            spill
        } else {
            let avail = match avail_override {
                Some(v) => v,
                None => {
                    let live = group_dist_live_bytes(g);
                    let local = g.dist_budget.saturating_sub(live);
                    let eb = g.exec_budget;
                    let room = if eb.is_null() || (*eb).total == u64::MAX {
                        u64::MAX
                    } else {
                        (*eb).total.saturating_sub((*eb).reserved)
                    };
                    let av = local.min(room);
                    let lim = sift_host_limit_get(c"dist_bucket_bytes".as_ptr(), -1);
                    if lim > 0 { av.min(lim as u64) } else { av }
                }
            };
            let (cx, keys) = (McxtRef::from_raw(g.cx), crate::distinct::group_keys::GroupKeys::for_set(g, set));
            FusedSpill::new(cx, RsFusedSpill::new(cx, keys, avail, g.exec_budget)?)?
        };
        let result = write(g, spill.get_mut());
        *slot = Some(spill);
        result
    }
}
fn drain_fused(
    fd: ptr::NonNull<crate::hash::fused::CSiftFusedDistinct>,
    mut emit: impl FnMut(u32, u64, u64) -> Result<(), sift_host::SiftError>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_pg(|| {
            let mut it = crate::hash::fused::CSiftFusedIter { bucket: 0, idx: 0, drain: false };
            let (mut gid, mut val, mut mask) = (0u32, 0u64, 0u64);
            crate::hash::fused::sift_fused_iter_init(fd.as_ptr(), &mut it, true);
            let mut result = Ok(());
            while crate::hash::fused::sift_fused_iter_next(fd.as_ptr(), &mut it, &mut gid, &mut val, &mut mask) {
                if result.is_ok() {
                    result = emit(gid, val, mask);
                }
            }
            crate::hash::fused::sift_fused_free(fd.as_ptr());
            result
        })?
    }
}
pub fn sift_r3_dt_tiered_drain_slot(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    dt_tiered_drain_slot(g, set, slot)
}
pub(crate) fn dt_tiered_drain_slot(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut k = CSiftBytes { cx: ptr::null_mut(), buf: ptr::null_mut(), len: 0, cap: 0 };
        let ts = if !set.get(g).dstate.tiered.is_null() {
            *set.get(g).dstate.tiered.add(slot as usize)
        } else {
            ptr::null_mut()
        };
        let j = g.daggs()[slot as usize] as usize;
        sift_dkey_init(&raw mut k, g.cx);
        let groups_in_pairs = crate::group::dist_ops::group_dist_groups_in_pairs(g, set.get(g));
        if !set.get(g).dstate.tier.is_null() && *set.get(g).dstate.tier.add(slot as usize) == DIST_TIER_ACTIVE {
            let ht = &(*g.set_ptr(set.ordinal() as usize)).ht;
            for at in ht.occupied() {
                let s = ht.slot_ptr(at);
                let acc = ht.state_ptr(s).add(*g.off.add(j) as usize).cast::<Acc>();
                let result = if groups_in_pairs && tiered_tag(&*acc) == 0 {
                    crate::group::dist_ops::group_dist_note_group(g, set, s)
                } else {
                    let mut result = Ok(());
                    let key = &(*s).key;
                    super::direct::try_pg(|| {
                        crate::pipe::pg_exec::sift_tiered_drain_acc(
                            ts.cast::<crate::pipe::pg_exec::CSiftTieredSet>().as_mut(),
                            &mut *acc,
                            |val| {
                                if result.is_ok() {
                                    result = crate::leaf::dist_rows::group_dist_add_pair(
                                        g,
                                        set,
                                        slot,
                                        Some(&mut k),
                                        key,
                                        val as i64,
                                    );
                                }
                            },
                        );
                    })
                    .and(result)
                };
                if let Err(e) = result {
                    sift_dkey_free(&raw mut k);
                    return Err(e);
                }
            }
            *set.get(g).dstate.tier.add(slot as usize) = DIST_TIER_IDLE;
        }
        if !set.get(g).dstate.gflat.is_null() && !(*set.get(g).dstate.gflat.add(slot as usize)).is_null() {
            let st = crate::leaf::dist_rows::try_drain_gflat_slot(g, set, slot, &mut k, 5);
            if !st.is_ok() {
                sift_dkey_free(&raw mut k);
                return st;
            }
        }
        sift_dkey_free(&raw mut k);
        if !ts.is_null() {
            group_dist_note_peak(g);
            *set.get(g).dstate.tiered.add(slot as usize) = ptr::null_mut();
            super::direct::try_pg(|| {
                crate::group::dist_tiered::sift_tiered_free(ts);
            })?;
        }
        Ok(())
    }
}
pub(crate) fn dt_gflat_emit(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    k: i32,
    by_gid_io: &mut Option<GroupSlots<'_>>,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let agg_i = g.daggs()[k as usize] as usize;
        let off = *g.off.add(agg_i) as usize;
        let set = set.get(g);
        if set.ht.inline_ext() && by_gid_io.is_none() {
            *by_gid_io = Some(GroupSlots::new(&set.ht)?);
        }
        let flat = *set.dstate.gflat.add(k as usize);
        super::direct::try_pg(|| {
            let flat = &mut *flat.cast::<crate::pipe::pg_exec::CSiftDu64G>();
            crate::pipe::pg_exec::sift_du64g_set_budget(flat, avail);
            crate::pipe::pg_exec::sift_du64g_groups(flat, |gid, n| {
                add_count(set, by_gid_io.as_ref(), gid, off, n);
            });
        })
    }
}
pub(crate) fn dt_fused_finish_one(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    f: i32,
    by_gid_io: &mut Option<GroupSlots<'_>>,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = set.get(g);
        if set.nk > 0 && set.ht.inline_ext() && by_gid_io.is_none() {
            *by_gid_io = Some(GroupSlots::new(&set.ht)?);
        }
        let mut ctx = DrainCtx { g, set, by_gid: by_gid_io.as_ref(), fg: &g.fused_groups()[f as usize] };
        crate::guard::call_host(|eb| {
            super::leaves::sift_pg_fused_each(
                (*set.dstate.fused.add(f as usize)).cast(),
                (fused_finish_cb as *const ()).cast(),
                (&raw mut ctx).cast(),
                avail,
                eb,
            )
        })
    }
}
pub(crate) fn dt_fused_spill_finish(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    f: i32,
    rs: &mut RsFusedSpill,
    avail: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let fg = &raw const g.fused_groups()[f as usize];
        let (mut nparts, mut part) = (0u32, 0u32);
        loop {
            crate::abi::pg_leaves::check_interrupts()?;
            rs.finish_part(part, avail, &mut nparts)?;
            while let Some((prefix, mask)) = rs.next_emit() {
                let plen = prefix.len() as u32;
                crate::group::dist::group_dist_emit_mask(g, set, fg, prefix.as_ptr(), plen, mask)?;
            }
            if part >= nparts {
                break;
            }
            part += 1;
        }
        Ok(())
    }
}
fn emit_fused_mask_bits(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    dslots: &[u32],
    kbuf: Option<&mut CSiftBytes>,
    slot_key: Option<&[u64; 2]>,
    (val, mut mask): (u64, u64),
    (mut put_pair, mut put_scalar): (
        impl FnMut(
            &mut CSiftAggGroup,
            SetIndex,
            u32,
            Option<&mut CSiftBytes>,
            &[u64; 2],
            i64,
        ) -> Result<(), sift_host::SiftError>,
        impl FnMut(&mut CSiftAggGroup, SetIndex, u32, Option<&mut CSiftBytes>, i64) -> Result<(), sift_host::SiftError>,
    ),
) -> Result<(), sift_host::SiftError> {
    let mut kbuf = kbuf;
    while mask != 0 {
        let bit = mask.trailing_zeros() as usize;
        mask &= mask - 1;
        let dslot = dslots[bit];
        if let Some(key) = slot_key {
            put_pair(g, set, dslot, kbuf.as_deref_mut(), key, val as i64)?;
        } else {
            put_scalar(g, set, dslot, kbuf.as_deref_mut(), val as i64)?;
        }
    }
    Ok(())
}

pub(crate) fn dt_fused_flush_to_dist(g: &mut CSiftAggGroup, set: SetIndex, f: i32) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(fd) = ptr::NonNull::new((*set.get(g).dstate.fused.add(f as usize)).cast()) else { return Ok(()) };
        group_dist_note_peak(g);
        let mut k = CSiftBytes { cx: ptr::null_mut(), buf: ptr::null_mut(), len: 0, cap: 0 };
        sift_dkey_init(&raw mut k, g.cx);
        let by_gid = if set.get(g).nk > 0 {
            match GroupSlots::new(&set.get(g).ht) {
                Ok(p) => Some(p),
                Err(e) => {
                    sift_dkey_free(&raw mut k);
                    return Err(e);
                }
            }
        } else {
            None
        };
        *set.get(g).dstate.fused.add(f as usize) = ptr::null_mut();

        let result = if g.dist_put.is_some() {
            let dslots = g.fused_groups()[f as usize].dslots;
            drain_fused(fd, |gid, val, mask| {
                let s = by_gid.as_ref().map_or(ptr::null(), |slots| ptr::from_ref(slots.slot(&set.get(g).ht, gid)));
                if let Some(fp) = g.dist_fused_put {
                    return super::direct::try_pg(|| fp(g.dist_arg, set.ordinal(), f as u32, s, val, mask));
                }
                let slot_key = (set.get(g).nk != 0).then(|| (*s).key);
                emit_fused_mask_bits(
                    g,
                    set,
                    &dslots,
                    Some(&mut k),
                    slot_key.as_ref(),
                    (val, mask),
                    (
                        |g, set, dslot, kb, key, v| {
                            crate::leaf::dist_rows::group_dist_add_pair(g, set, dslot, kb, key, v)
                        },
                        |g, set, dslot, kb, v| {
                            let Some(kb) = kb else { return Ok(()) };
                            sift_dkey_reset(kb);
                            crate::distinct::key::integer(kb, v)?;
                            crate::leaf::dist::call_dist_put(
                                g,
                                set,
                                dslot,
                                crate::guard::opt_slice(kb.buf, kb.len as usize),
                            )
                        },
                    ),
                )
            })
        } else {
            with_fused_spill(g, set, f, None, |g, spill| {
                drain_fused(fd, |gid, val, mask| {
                    let Some(slots) = &by_gid else { return spill.put(&[], val, mask) };
                    let slot_key = slots.slot(&set.get(g).ht, gid).key;
                    let key =
                        group_dist_put_slot_prefix(g, &*g.set_ptr(set.ordinal() as usize), Some(&mut k), &slot_key)?;
                    spill.put(opt_slice(key.buf, key.len as usize), val, mask)
                })
            })
        };
        drop(by_gid);
        sift_dkey_free(&raw mut k);
        group_dist_note_peak(g);
        result
    }
}
pub(crate) fn dt_fused_create(
    cx: &HostMemCtx,
    avail: u64,
) -> Result<ptr::NonNull<sift_abi::handles::SiftFusedDistinct>, sift_host::SiftError> {
    let mut value = ptr::null_mut();
    unsafe {
        crate::guard::call_host(|eb| super::leaves::sift_pg_fused_create(cx.as_ptr(), &mut value, avail, eb))?;
    }
    ptr::NonNull::new(value).ok_or_else(|| sift_host::SiftError::invariant("missing fused distinct table"))
}
pub fn sift_r3_dt_fused_emit_mask_to_dist(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    f: i32,
    s: Option<&CSiftAggSlot64>,
    val: u64,
    mask: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dslots = g.fused_groups()[f as usize].dslots;
        if let Some(fp) = g.dist_fused_put {
            let set_idx = set.ordinal();
            return super::direct::try_pg(|| {
                fp(g.dist_arg, set_idx, f as u32, s.map_or(ptr::null(), ptr::from_ref), val, mask);
            });
        }
        if g.dist_put.is_none() {
            return with_fused_spill(g, set, f, None, |g, spill| {
                let Some(slot) = s else { return spill.put(&[], val, mask) };
                let k = group_dist_put_slot_prefix(g, &*g.set_ptr(set.ordinal() as usize), None, &slot.key)?;
                spill.put(opt_slice(k.buf, k.len as usize), val, mask)
            });
        }
        emit_fused_mask_bits(
            g,
            set,
            &dslots,
            None,
            s.map(|slot| &slot.key),
            (val, mask),
            (
                |g, set, dslot, kb, key, v| crate::leaf::dist_rows::group_dist_add_pair(g, set, dslot, kb, key, v),
                |g, set, dslot, _, v| {
                    sift_dkey_reset(&mut g.dkey);
                    crate::distinct::key::integer(&mut g.dkey, v)?;
                    crate::leaf::dist::call_dist_put(
                        g,
                        set,
                        dslot,
                        crate::guard::opt_slice(g.dkey.buf, g.dkey.len as usize),
                    )
                },
            ),
        )
    }
}
