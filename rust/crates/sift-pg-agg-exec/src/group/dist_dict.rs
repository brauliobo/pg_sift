use crate::abi::agg::CSiftKeyDict;
use crate::abi::agg::{CAggSet, CSiftAggGroup};
use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_free;
use crate::common::{alloc_pg_bytes, vec_is_valid};
use crate::filter::pivot::sift_fmasks_bits;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_ht::hash::hash1;
use sift_vec::VEC_LEN;
const DICT_PAIRS_CAP: usize = 4 * VEC_LEN;
const DICT_PAIRS_PROBE: usize = 8;
#[repr(C)]
struct AggDictPairs {
    pair: [u64; DICT_PAIRS_CAP],
    epoch: [u32; DICT_PAIRS_CAP],
    cur: u32,
    gen_id: u64,
    n: u32,
    bytes: u32,
    ht_gen: u32,
}
impl AggDictPairs {
    #[inline]
    fn next_epoch(&mut self) {
        self.cur = self.cur.wrapping_add(1);
        if self.cur == 0 {
            self.epoch.fill(0);
            self.cur = 1;
        }
    }
    #[inline]
    fn seen(&mut self, pair: u64) -> bool {
        let mask = DICT_PAIRS_CAP - 1;
        let home = (hash1(pair) as usize) & mask;
        for d in 0..DICT_PAIRS_PROBE {
            let i = (home + d) & mask;
            if self.epoch[i] != self.cur {
                self.epoch[i] = self.cur;
                self.pair[i] = pair;
                return false;
            }
            if self.pair[i] == pair {
                return true;
            }
        }
        self.pair[home] = pair;
        false
    }
}
#[derive(Debug)]
pub struct SiftRsGroupDistDictFilterArgs<'a0> {
    pub g_raw: *mut c_void,
    pub set_raw: *mut c_void,
    pub j: c_int,
    pub argvec: *const *mut CSiftVec,
    pub n: u16,
    pub miss_rows: *mut u16,
    pub miss_slots: *mut *mut CSiftAggSlot64,
    pub n_miss_out: &'a0 mut u16,
    pub err: *mut SiftErrBuf,
}
pub unsafe fn sift_rs_group_dist_dict_filter(
    SiftRsGroupDistDictFilterArgs {
        g_raw,
        set_raw,
        j,
        argvec,
        n,
        miss_rows,
        miss_slots,
        n_miss_out,
        err,
    }: SiftRsGroupDistDictFilterArgs<'_>,
) -> SiftStatus {
    unsafe {
        let (g, set, spec) = {
            let g = &*g_raw.cast::<CSiftAggGroup>();
            (g, &mut *set_raw.cast::<CAggSet>(), &*g.spec)
        };
        let fclause = (*spec.agg.add(j as usize)).fclause;
        let fbits = if fclause > 0 && g.filters_active {
            sift_fmasks_bits(g.fmasks, fclause - 1)
        } else {
            ptr::null()
        };
        let v = &*(*argvec.add(j as usize));
        let codes = v.data.cast::<u32>();
        let kd = &*v.dict.cast::<CSiftKeyDict>();
        let src_bytes = *kd.d.off.add(kd.d.n as usize);
        let slot_idx = (*g.dslot.add(j as usize)) as usize;
        let (ndist, cx, ht_gen) = (g.ndist as usize, g.cx, set.ht.gen_id);
        let mut dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
        if dpairs.is_null() {
            let p = alloc_pg_bytes(cx, ndist * size_of::<*mut AggDictPairs>(), 8, true, err);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            dpairs = p.cast();
            set.dstate.dpairs = dpairs.cast();
        }
        let mut p_ptr = *dpairs.add(slot_idx);
        if p_ptr.is_null() {
            let p = alloc_pg_bytes(cx, size_of::<AggDictPairs>(), 8, true, err);
            if p.is_null() {
                return SiftStatus::ErrOom;
            }
            p_ptr = p.cast();
            *dpairs.add(slot_idx) = p_ptr;
        }
        let pairs = &mut *p_ptr;
        if kd.gen_id == 0
            || pairs.cur == 0
            || pairs.gen_id != kd.gen_id
            || pairs.n != kd.d.n
            || pairs.bytes != src_bytes
            || pairs.ht_gen != ht_gen
        {
            pairs.next_epoch();
            pairs.gen_id = kd.gen_id;
            pairs.n = kd.d.n;
            pairs.bytes = src_bytes;
            pairs.ht_gen = ht_gen;
        }
        let (sel, gslots, mut nm) = (g.sel.as_ptr(), g.slots.as_ptr(), 0usize);
        for (k, &r) in sift_pg_base::guard::opt_slice(sel, usize::from(n))
            .iter()
            .enumerate()
        {
            let ru = usize::from(r);
            if !fbits.is_null() && (((*fbits.add(ru >> 6)) >> (ru & 63)) & 1) == 0 {
                continue;
            }
            if !vec_is_valid(v, ru) {
                continue;
            }
            let slot = *gslots.add(k);
            let pair = (u64::from((*slot).ext_idx) << 32) | u64::from(*codes.add(ru));
            if pairs.seen(pair) {
                continue;
            }
            *miss_rows.add(nm) = r;
            *miss_slots.add(nm) = slot;
            nm += 1;
        }
        *n_miss_out = nm as u16;
        SiftStatus::Ok
    }
}
pub unsafe fn group_dist_dict_pairs_free(g_raw: *mut c_void, set_raw: *mut c_void) {
    unsafe {
        let (g, set) = (
            &*g_raw.cast::<CSiftAggGroup>(),
            &mut *set_raw.cast::<CAggSet>(),
        );
        let dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
        if dpairs.is_null() {
            return;
        }
        let ndist = g.ndist as usize;
        for &p in sift_pg_base::guard::opt_slice(dpairs, ndist) {
            sift_pg_base::guard::free_opt(p);
        }
        sift_host_free(dpairs);
        set.dstate.dpairs = ptr::null_mut();
    }
}
