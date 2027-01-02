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
pub fn sift_lock_set_rows(
    set: &CSiftLockSet,
    vec: &CSiftVec,
    in_mask: &[u64],
    n_raw: u16,
    out_mask: &mut [u64],
) -> u16 {
    if n_raw == 0 {
        return 0;
    }
    let n = usize::from(n_raw).min(VEC_LEN);
    let nw = n.div_ceil(64).min(in_mask.len()).min(out_mask.len());
    let (vals, valid_opt) = unsafe {
        let ptr: *const i64 = vec.data_mut_ptr().cast();
        let vals = crate::guard::opt_slice(ptr, n);
        let valid_opt = if !vec.all_valid && !vec.valid_mut_ptr().is_null() {
            Some(crate::guard::opt_slice(vec.valid_mut_ptr(), nw))
        } else {
            None
        };
        (vals, valid_opt)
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
pub fn sift_lock_compact(sel: &mut [u16], slots: &mut [*mut CSiftAggSlot64]) -> u16 {
    let len = sel.len().min(slots.len());
    let mut m = 0usize;
    for k in 0..len {
        if !slots[k].is_null() {
            sel[m] = sel[k];
            slots[m] = slots[k];
            m += 1;
        }
    }
    m as u16
}
