use crate::abi::agg::{CAggSet, CSiftAggGroup, CSiftKeyDict};
use crate::abi::svec_typed::SvecSlice;
use crate::abi::vec::CSiftAggSlot64;
use crate::c::sift_host_free;
use crate::common::{pg_alloc_bytes, vec_is_valid};
use crate::filter::pivot::sift_fmasks_bits;
use crate::shared::exec_abi_vec::CSiftVec;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_host::SiftError;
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
pub unsafe fn sift_rs_group_dist_dict_filter(
    g_raw: *mut CSiftAggGroup,
    set_raw: *mut CAggSet,
    j: c_int,
    argvec: *const *mut CSiftVec,
    n: u16,
    miss_rows: *mut u16,
    miss_slots: *mut *mut CSiftAggSlot64,
) -> Result<u16, SiftError> {
    unsafe {
        let (g, set, spec) = {
            let g = &*g_raw;
            (g, &mut *set_raw, &*g.spec)
        };
        let fclause = spec.calls[j as usize].fclause;
        let fbits = if fclause > 0 && g.filters_active { sift_fmasks_bits(g.fmasks, fclause - 1) } else { ptr::null() };
        let v = &*(*argvec.add(j as usize));
        let kd = &*v.dict_ptr().cast::<CSiftKeyDict>();
        let src_bytes = *kd.d.off.add(kd.d.n as usize);
        let slot_idx = (*g.dslot.add(j as usize)) as usize;
        let (ndist, cx, ht_gen) = (g.ndist() as usize, g.cx, set.ht.gen_id());
        let mut dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
        if dpairs.is_null() {
            dpairs = pg_alloc_bytes(cx, ndist * size_of::<*mut AggDictPairs>(), 8, true)?.cast();
            set.dstate.dpairs = dpairs.cast();
        }
        let mut p_ptr = *dpairs.add(slot_idx);
        if p_ptr.is_null() {
            p_ptr = pg_alloc_bytes(cx, size_of::<AggDictPairs>(), 8, true)?.cast();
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
        let rows = g.sel[..usize::from(n)].last().map_or(0, |&r| usize::from(r) + 1);
        let codes = match SvecSlice::from_raw(v.ty(), v.data_mut_ptr(), rows) {
            Some(SvecSlice::Dict32(codes)) => codes,
            _ => &[],
        };
        let mut nm = 0usize;
        for (&r, &slot) in g.sel[..usize::from(n)].iter().zip(&g.slots) {
            let ru = usize::from(r);
            if !fbits.is_null() && (((*fbits.add(ru >> 6)) >> (ru & 63)) & 1) == 0 {
                continue;
            }
            if !vec_is_valid(v, ru) {
                continue;
            }
            let Some(&code) = codes.get(ru) else {
                return Err(SiftError::invariant("invalid distinct dictionary vector"));
            };
            let pair = (u64::from((*slot).ext_idx) << 32) | u64::from(code);
            if pairs.seen(pair) {
                continue;
            }
            *miss_rows.add(nm) = r;
            *miss_slots.add(nm) = slot;
            nm += 1;
        }
        Ok(nm as u16)
    }
}
pub unsafe fn group_dist_dict_pairs_free(g_raw: *mut CSiftAggGroup, set_raw: *mut CAggSet) {
    unsafe {
        let (g, set) = (&*g_raw, &mut *set_raw);
        let dpairs = set.dstate.dpairs.cast::<*mut AggDictPairs>();
        if dpairs.is_null() {
            return;
        }
        let ndist = g.ndist() as usize;
        for &p in sift_pg_base::guard::opt_slice(dpairs, ndist) {
            sift_pg_base::guard::free_opt(p);
        }
        sift_host_free(dpairs);
        set.dstate.dpairs = ptr::null_mut();
    }
}
