pub use crate::abi::vec::{CSiftAggSlot64, CSiftPackSpec, CSiftSaltedHT as CSiftSaltedHt};
use crate::shared::exec_abi_vec::CSiftVec;
use sift_agg_group::LOCK_SET_MAX;
use sift_vec::VEC_LEN;
/// C-ABI mirror of `SiftLockSet` in `src/agg/gen/gen.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftLockSet {
    pub built: bool,
    pub usable: bool,
    pub n: u8,
    pub v: [i64; LOCK_SET_MAX],
}
crate::pg_safe_fns! {
#[inline]
#[cfg(feature = "host-pg")]
    slot_key0(ht: &CSiftSaltedHt, slot: &CSiftAggSlot64, pack: Option<&CSiftPackSpec>) -> Option<i64> => {
    if ht.key_is_wide() {
        if (slot.key[1] & 1) != 0 {
            return None;
        }
        if slot.key[0] == 0 {
            return None;
        }
        // SAFETY: this occupied slot belongs to the wide table, which owns its length-prefixed key.
        let bytes = {
            let mut len = 0;
            let data = crate::abi::inline::sift_ht_wide_key(ht, slot, &mut len);
            crate::guard::opt_slice(data, len as usize)
        };
        return Some(i64::from_ne_bytes(*bytes.first_chunk()?));
    }
    if let Some(spec) = pack {
        return spec.unpack(slot.key, 0);
    }
    if slot.key[1] == 0 { Some(slot.key[0] as i64) } else { None }
};
}
#[cfg(feature = "host-pg")]
pub fn sift_lock_set_build(
    dst: &mut CSiftLockSet,
    table: &CSiftSaltedHt,
    pack: Option<&CSiftPackSpec>,
    int_key0: bool,
) {
    let mut lock_set = sift_agg_group::LockSet::new();
    let (mut keys, mut ok) = (Vec::new(), int_key0);
    if ok {
        for slot in table.groups() {
            match slot_key0(table, slot, pack) {
                Some(x) => keys.push(Some(x)),
                None => {
                    ok = false;
                    break;
                }
            }
        }
    }
    if ok {
        lock_set.build_from_values(&keys);
    } else {
        lock_set.build_from_values(&[]);
    }
    dst.built = lock_set.is_built();
    dst.usable = lock_set.is_usable();
    let vals = lock_set.values();
    dst.n = vals.len() as u8;
    dst.v[..vals.len()].copy_from_slice(vals);
}
pub unsafe fn sift_lock_set_rows(
    ls: *const CSiftLockSet,
    k0: *const CSiftVec,
    mask: *const u64,
    n_raw: u16,
    out: *mut u64,
) -> u16 {
    unsafe {
        if ls.is_null() || k0.is_null() || mask.is_null() || out.is_null() || n_raw == 0 {
            return 0;
        }
        let (set, vec) = (&*ls, &*k0);
        let n = usize::from(n_raw).min(VEC_LEN);
        let nw = n.div_ceil(64);
        let (vals, in_mask, out_mask) = (
            {
                let ptr: *const i64 = vec.data_mut_ptr().cast();
                crate::guard::opt_slice(ptr, n)
            },
            crate::guard::opt_slice(mask, nw),
            crate::guard::opt_slice_mut(out, nw),
        );
        let valid_opt = if !vec.all_valid && !vec.valid_mut_ptr().is_null() {
            Some(crate::guard::opt_slice(vec.valid_mut_ptr(), nw))
        } else {
            None
        };
        let set_vals = &set.v[..usize::from(set.n).min(LOCK_SET_MAX)];
        let mut kept = 0u16;
        for w in 0..nw {
            let mut active = in_mask[w];
            if let Some(vwords) = valid_opt {
                active &= vwords[w];
            }
            let mut word = 0u64;
            while active != 0 {
                let bit = active.trailing_zeros() as usize;
                active &= active - 1;
                let r = w * 64 + bit;
                if r < n && set_vals.contains(&vals[r]) {
                    word |= 1u64 << bit;
                    kept += 1;
                }
            }
            out_mask[w] = word;
        }
        kept
    }
}
pub unsafe fn sift_lock_compact(sel: *mut u16, slots: *mut *mut CSiftAggSlot64, n: u16) -> u16 {
    if sel.is_null() || slots.is_null() || n == 0 {
        return 0;
    }
    let len = usize::from(n);
    let (sel_slice, slot_slice) =
        unsafe { (crate::guard::opt_slice_mut(sel, len), crate::guard::opt_slice_mut(slots, len)) };
    let mut m = 0usize;
    for k in 0..len {
        if !slot_slice[k].is_null() {
            sel_slice[m] = sel_slice[k];
            slot_slice[m] = slot_slice[k];
            m += 1;
        }
    }
    m as u16
}
