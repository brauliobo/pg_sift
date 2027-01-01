use crate::abi::spec::SIFT_AGG_MAX_KEYS;
use crate::abi::vec::{CSiftAggSlot64, CSiftSaltedHT};
use crate::common::vec_int_at;
use crate::distinct::key::{append, sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::dist::{AggDistKeyFn, group_dist_dist_of};
use crate::group::dist_tiered::DIST_TIER_MOVED;
use crate::group::fast::CSiftInlineKey16;
use crate::group::rec::CSiftAggStrIn;
use crate::group::summary::group_dist_note_peak;
use crate::leaf::append_bytes;
use crate::leaf::dist::{DistinctInput, call_dist_put};
use crate::spill::group::SetIndex;
use crate::spill::group::group_keys_put;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
unsafe fn put_group_key(k: *mut CSiftBytes, nulls: u64, p: *const u8, len: u32) -> Result<(), SiftError> {
    let plen = size_of::<u64>() as u32 + len;
    unsafe {
        let key = &mut *k;
        append(key, &plen.to_ne_bytes())?;
        append(key, &nulls.to_ne_bytes())?;
        append(key, crate::common::opt_slice(p, len as usize))
    }
}
pub unsafe fn sift_r3_dist_plain_row(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    input: DistinctInput<'_>,
    row_key: bool,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_dkey_reset(&mut g.dkey);
        if row_key {
            input.append(&mut g.dkey, r)?;
        } else {
            crate::distinct::key::integer(&mut g.dkey, vec_int_at(input.first, usize::from(r)))?;
        }
        call_dist_put(g, set, input.slot, g.dkey.buf, g.dkey.len)
    }
}
pub use crate::leaf::grp_compact::group_dist_dict_rows_rs as sift_r3_dist_dict_rows;
pub(crate) unsafe fn group_dist_put_slot_prefix<'a>(
    g: &'a mut CSiftAggGroup,
    set: &CAggSet,
    scratch: Option<&'a mut CSiftBytes>,
    slot_key: &[u64; 2],
) -> Result<&'a mut CSiftBytes, SiftError> {
    unsafe {
        if !g.gkeys.is_null() {
            let mut keys = [0i64; SIFT_AGG_MAX_KEYS];
            let mut str_in = [CSiftAggStrIn { p: ptr::null(), len: 0 }; SIFT_AGG_MAX_KEYS];
            let mut nulls = 0u64;
            crate::spill::group::group_slot_keys(
                g,
                set,
                slot_key,
                keys.as_mut_ptr(),
                str_in.as_mut_ptr().cast(),
                &mut nulls,
            );
            g.kbuf.len = 0;
            let hash = group_keys_put(g.gkeys, set, keys.as_ptr(), str_in.as_ptr(), nulls, &mut g.kbuf)?;
            let plen = (2 * size_of::<u64>() + g.kbuf.len) as u32;
            let key = scratch.unwrap_or(&mut g.dkey);
            sift_dkey_reset(key);
            let mut hdr = [0u8; 20];
            hdr[..4].copy_from_slice(&plen.to_ne_bytes());
            hdr[4..12].copy_from_slice(&nulls.to_ne_bytes());
            hdr[12..20].copy_from_slice(&hash.to_ne_bytes());
            append(key, &hdr)?;
            append(key, crate::common::opt_slice(g.kbuf.buf, g.kbuf.len))?;
            Ok(key)
        } else {
            let (p, len, nulls) = if set.wide {
                let wr = crate::abi::pg_leaves::u64_p::<u8>(slot_key[0]).cast_const();
                let wlen = ptr::read_unaligned(wr.cast::<u32>());
                (wr.add(4), wlen, slot_key[1])
            } else if set.packed {
                (slot_key.as_ptr().cast::<u8>(), size_of::<CSiftInlineKey16>() as u32, 0u64)
            } else {
                (slot_key.as_ptr().cast::<u8>(), size_of::<i64>() as u32, slot_key[1])
            };
            let key = scratch.unwrap_or(&mut g.dkey);
            sift_dkey_reset(key);
            put_group_key(key, nulls, p, len)?;
            Ok(key)
        }
    }
}
pub(crate) unsafe fn group_dist_add_pair(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
    scratch: Option<&mut CSiftBytes>,
    slot_key: &[u64; 2],
    value: i64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let k = group_dist_put_slot_prefix(g, &*g.set_ptr(set.ordinal() as usize), scratch, slot_key)?;
        crate::distinct::key::integer(k, value)?;
        let (buf, len) = (k.buf, k.len);
        crate::leaf::dist::try_call_dist_put(g, set, slot, buf, len)
    }
}
pub unsafe fn sift_r3_dist_row_to_dist_pg(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    input: DistinctInput<'_>,
    r: u16,
    slot_key: &[u64; 2],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        group_dist_put_slot_prefix(g, &*g.set_ptr(set.ordinal() as usize), None, slot_key)?;
        input.append(&mut g.dkey, r)?;
        call_dist_put(g, set, input.slot, g.dkey.buf, g.dkey.len)
    }
}
pub unsafe fn sift_r3_dist_gflat_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || crate::pipe::pg_exec::sift_du64g_create(McxtRef::from_raw(cx.cast()), budget).cast(),
            |value| *out = value,
        )
    }
}
pub unsafe fn sift_r3_dist_gflat_add_batch(
    d: *mut c_void,
    gid: *const u32,
    val: *const u64,
    m: u32,
    done_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || {
                u64::from(crate::pipe::pg_exec::sift_du64g_add_batch(
                    &mut *d.cast(),
                    crate::guard::opt_slice(gid, m as usize),
                    crate::guard::opt_slice(val, m as usize),
                ))
            },
            |value| *done_out = value as u32,
        )
    }
}
#[derive(Debug)]
pub struct GroupSlots<'a>(PgSlice<'a, u32>);

impl GroupSlots<'_> {
    /// # Safety
    /// The current context must outlive the drain. The table must not grow during it.
    pub(super) unsafe fn new(ht: &CSiftSaltedHT) -> Result<Self, SiftError> {
        let n = ht.ext_used().max(1) as usize;
        // SAFETY: the zeroed huge allocation is uniquely owned until the drain ends.
        let mut slots = unsafe {
            let p = crate::abi::vec::allocate(ptr::null_mut(), n * size_of::<u32>(), 8, true)?;
            PgSlice::from_raw(ptr::slice_from_raw_parts_mut(p.cast::<u32>(), n))
        }
        .ok_or_else(|| SiftError::invariant("null group slot allocation"))?;
        for at in ht.occupied() {
            if let Some(slot) = ht.slot(at) {
                slots[slot.ext_idx as usize] = at;
            }
        }
        Ok(Self(slots))
    }

    /// # Safety
    /// The drain emits only group numbers from this unchanged table.
    #[inline]
    pub(super) unsafe fn slot(&self, ht: &CSiftSaltedHT, gid: u32) -> *mut CSiftAggSlot64 {
        // SAFETY: each emitted group was indexed once before the drain.
        unsafe { ht.slot_ptr(*self.0.as_ptr().add(gid as usize)) }
    }
}

pub(crate) unsafe fn try_drain_gflat_slot(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
    k: &mut CSiftBytes,
    sub_op: u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let by_gid = GroupSlots::new(&set.get(g).ht)?;
        let gf_p = set.get(g).dstate.gflat.add(slot as usize);
        let mut result = Ok(());
        super::direct::try_pg(|| {
            use crate::pipe::pg_exec::*;
            let d = &mut *(*gf_p).cast::<CSiftDu64G>();
            if sub_op == 5 {
                sift_du64g_set_budget(d, sift_du64g_bytes(d));
            }
            sift_du64g_pairs(d, |gid, v| {
                if result.is_ok() {
                    let s = by_gid.slot(&set.get(g).ht, gid);
                    result = group_dist_add_pair(g, set, slot, Some(k), &(*s).key, v as i64);
                }
            });
        })?;
        result?;
        drop(by_gid);
        group_dist_note_peak(core::ptr::from_mut(g).cast());
        let st = super::direct::try_pg(|| {
            crate::common::free_owned_handle((*gf_p).cast::<crate::pipe::pg_exec::CSiftDu64G>());
        });
        *gf_p = ptr::null_mut();
        st
    }
}
pub unsafe fn sift_r3_dist_gflat_move(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { dist_gflat_move(g, set, slot) }
}
pub(crate) unsafe fn dist_gflat_move(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut k = CSiftBytes { cx: ptr::null_mut(), buf: ptr::null_mut(), len: 0, cap: 0 };
        sift_dkey_init(&raw mut k, g.cx);
        let st = try_drain_gflat_slot(g, set, slot, &mut k, 2);
        sift_dkey_free(&raw mut k);
        if st.is_ok() {
            *set.get(g).dstate.tier.add(slot as usize) = DIST_TIER_MOVED;
        }
        st
    }
}
pub unsafe fn sift_r3_dist_fold_value_pg(
    g: &mut CSiftAggGroup,
    slot: u32,
    key: *const i64,
    str_in: *const CSiftAggStrIn,
    nulls: u64,
    value: u64,
    text: *const u8,
    len: u32,
    is_text: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = g.set_ptr(0);
        let k = &mut g.dkey;
        sift_dkey_reset(&mut *k);
        if (*set).nk > 0 {
            g.kbuf.len = 0;
            if (*set).packed {
                let pack = &(*set).pack;
                let (packed, _) = pack.pack(crate::common::opt_slice(key, pack.nk as usize), nulls);
                append_bytes(&mut g.kbuf, packed.u64s.map(u64::to_ne_bytes).as_flattened())?;
            } else if (*set).wide {
                let strs = str_in;
                for i in 0..(*set).nk as usize {
                    if ((nulls >> i) & 1) == 0 {
                        let si = &*strs.add(i);
                        if !si.p.is_null() {
                            crate::leaf::append_text_key(&mut g.kbuf, crate::guard::opt_slice(si.p, si.len as usize))?;
                        } else {
                            append_bytes(&mut g.kbuf, &(*key.add(i)).to_ne_bytes())?;
                        }
                    }
                }
            } else {
                let x = if (nulls & 1) != 0 { 0i64 } else { *key };
                append_bytes(&mut g.kbuf, &x.to_ne_bytes())?;
            }
            put_group_key(k, nulls, g.kbuf.buf, g.kbuf.len as u32)?;
        }
        if is_text {
            crate::distinct::key::bytes(&mut *k, text.cast(), len)?;
        } else {
            crate::distinct::key::integer(&mut *k, value as i64)?;
        }
        let key = crate::common::opt_slice(g.dkey.buf, g.dkey.len as usize);
        group_dist_dist_of(g, SetIndex::at(0))?.add_key(slot, key)
    }
}
pub unsafe fn sift_r3_dist_finish_add_fn() -> AggDistKeyFn {
    unsafe extern "C" fn finish_add_cb(arg: *mut c_void, set_idx: u32, slot: u32, key: *const c_void, len: u32) {
        crate::common::pg_run_void(|| unsafe {
            let g = &mut *arg.cast::<CSiftAggGroup>();
            group_dist_dist_of(g, SetIndex::at(set_idx))?
                .add_key(slot, crate::common::opt_slice(key.cast(), len as usize))
        })
    }
    finish_add_cb
}
