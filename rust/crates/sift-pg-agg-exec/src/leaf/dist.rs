use crate::abi::par::SIFT_BUDGET_HASH_MEM;
use crate::abi::spec::CSiftAggSpec;
use crate::common::agg_class_of_oid;
use crate::consts::SAGG_C_F64;
use crate::distinct::exact::{DistinctOutput, RsDistinct};
use crate::distinct::fused_spill::RsFusedSpill;
use crate::distinct::group_keys::GroupKeys;
use crate::group::abi::{CAggSet, CSiftAggGroup, CSiftBytes};
use crate::group::dist::{dist_valued, group_dist_dist_of};
use crate::group::fast::CSiftInlineKey16;
use crate::group::summary::group_dist_note_peak;
use crate::host::sift_mem_raw_bytes;
use crate::pg::externs::sift_rs_owned_drop;
use crate::shared::exec_abi_vec::CSiftVec;
use crate::spill::group::SetIndex;
use crate::spill::group::group_keys_take;
use core::cell::Cell;
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::acc::Acc;
use sift_abi::handles::SiftRsOwned;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::mcxt::pg_own_box;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[derive(Debug)]
pub(crate) struct DistinctWrap {
    cx: McxtRef<'static>,
    pub(crate) rs: RsDistinct,
    emitting_bytes: Cell<Option<u64>>,
}
#[derive(Debug)]
struct GroupBox<T> {
    own: *mut SiftRsOwned,
    value: T,
}
#[repr(transparent)]
#[derive(Debug)]
pub(crate) struct GroupOwned<T>(ptr::NonNull<u8>, core::marker::PhantomData<T>);

impl<T: 'static> GroupOwned<T> {
    /// # Safety
    /// Keep this owner inside the executor whose context registers its cleanup.
    pub(crate) unsafe fn new(cx: McxtRef<'_>, value: T) -> Result<Self, sift_host::SiftError> {
        unsafe {
            let (wrap, own) = pg_own_box(cx.as_ptr(), GroupBox { own: ptr::null_mut(), value })?;
            (*wrap).own = own;
            Ok(Self(ptr::NonNull::from(&mut *wrap).cast(), core::marker::PhantomData))
        }
    }

    pub(crate) fn get(&self) -> &T {
        unsafe { &self.0.cast::<GroupBox<T>>().as_ref().value }
    }

    pub(crate) fn get_mut(&mut self) -> &mut T {
        unsafe { &mut self.0.cast::<GroupBox<T>>().as_mut().value }
    }

    pub(crate) fn release(self) {
        unsafe { sift_rs_owned_drop(self.0.cast::<GroupBox<T>>().as_ref().own) }
    }
}

pub(crate) type DistinctCounter = GroupOwned<DistinctWrap>;
impl DistinctCounter {
    pub(crate) fn bytes(&self) -> u64 {
        let d = self.0.cast::<GroupBox<DistinctWrap>>().as_ptr();
        // Emission re-enters budget accounting with rs exclusively borrowed.
        unsafe { (*d).value.emitting_bytes.get().unwrap_or_else(|| (*d).value.rs.bytes_used()) }
    }

    pub(crate) fn counter(&self) -> &RsDistinct {
        &self.get().rs
    }
}
pub(crate) type DictCounter = GroupOwned<crate::distinct::dict_seen::SiftRsDictSeen>;
pub(crate) type FusedSpill = GroupOwned<RsFusedSpill>;
#[inline]
fn pack_hash(ik: &CSiftInlineKey16) -> u64 {
    sift_ht::hash1(ik.u64s[0] ^ sift_ht::hash1(ik.u64s[1]))
}
#[derive(Clone, Copy, Debug)]
pub struct DistinctInput<'a> {
    pub(crate) first: &'a CSiftVec,
    extra: &'a [&'a CSiftVec],
    pub(crate) slot: u32,
}
impl<'a> DistinctInput<'a> {
    /// # Safety
    /// The batch supplies the primary lane for this call and the extra columns after
    /// both argument banks. Their headers and data stay shared for the batch.
    pub(crate) unsafe fn from_batch(
        spec: &'a CSiftAggSpec,
        j: usize,
        vectors: *const *mut CSiftVec,
        slot: u32,
    ) -> Result<Self, sift_host::SiftError> {
        unsafe {
            let first =
                (*vectors.add(j)).as_ref().ok_or_else(|| sift_host::SiftError::invariant("missing DISTINCT input"))?;
            let n = spec.calls[j].nxcols;
            let extra = if n > 0 {
                let base = spec.extra_vec(j);
                let tail = opt_slice(vectors.add(base), n as usize);
                if tail.iter().any(|v| v.is_null()) {
                    return Err(sift_host::SiftError::invariant("missing DISTINCT key column"));
                }
                // SAFETY: the pointers are non-null and refer to shared batch columns.
                opt_slice(tail.as_ptr().cast::<&CSiftVec>(), tail.len())
            } else {
                &[]
            };
            Ok(Self { first, extra, slot })
        }
    }

    pub(crate) unsafe fn append(self, key: &mut CSiftBytes, row: u16) -> Result<(), sift_host::SiftError> {
        unsafe {
            for v in core::iter::once(self.first).chain(self.extra.iter().copied()) {
                crate::vexpr::dkey::sift_dkey_vec(key, v, row)?;
            }
            Ok(())
        }
    }
}
pub unsafe fn call_dist_put(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
    buf: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { try_call_dist_put(g, set, slot, buf, len) }
}
pub(crate) unsafe fn try_call_dist_put(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
    buf: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if let Some(put_fn) = g.dist_put {
            let set_idx = set.ordinal();
            return super::direct::try_pg(|| {
                put_fn(g.dist_arg, set_idx, slot, buf.cast(), len);
            });
        }
        let d = group_dist_dist_of(g, set)?;
        d.add_key(slot, opt_slice(buf, len as usize))
    }
}
pub fn sift_r3_dist_hash_budget() -> u64 {
    sift_mem_raw_bytes(SIFT_BUDGET_HASH_MEM) as u64
}
pub(crate) unsafe fn dist_group_state(
    g: &mut CSiftAggGroup,
    set: &mut CAggSet,
    prefix: *const u8,
    plen: u32,
    out: &mut *mut u8,
) -> Result<(), sift_host::SiftError> {
    use crate::hash::table::{InsertKey, ht_probe_insert, reserve, upsert_batch};
    unsafe {
        let nulls = prefix.cast::<u64>().read_unaligned();
        let mut slot = ptr::null_mut();
        if !(*g).gkeys.is_null() {
            let mut keys = prefix.add(16).cast::<c_char>();
            let (layout, table) = crate::spill::group::SetKeys::split(set);
            slot = group_keys_take(g, layout, table, nulls, &mut keys)?;
        } else {
            let ht = &mut set.ht;
            reserve(ht, 1)?;
            let data = prefix.add(8);
            if set.wide {
                let len = plen - 8;
                let hash = sift_ht::hash1(sift_ht::hash_bytes(crate::guard::opt_slice(data, len as usize)) ^ nulls);
                let key = InsertKey::Wide(data, len, ptr::null(), 0, nulls);
                (slot, _) = ht_probe_insert(ht, hash, key, false)?;
            } else {
                let (key, hash) = if set.packed {
                    let key = data.cast::<CSiftInlineKey16>().read_unaligned();
                    (key.u64s, pack_hash(&key))
                } else {
                    let value = data.cast::<u64>().read_unaligned();
                    ([value, nulls], sift_ht::hash1(value))
                };
                upsert_batch(ht, &hash, &key, 1, &mut slot)?;
            }
        }
        *out = set.ht.state_ptr(slot);
        Ok(())
    }
}
pub(crate) use crate::spill::group_ops::sift_rs_group_spill_if_over as dist_spill_if_over;
pub(crate) unsafe fn dist_create_for_set(
    g: &CSiftAggGroup,
    set: &CAggSet,
    budget: u64,
) -> Result<DistinctCounter, sift_host::SiftError> {
    unsafe {
        let grouped = set.nk > 0;
        let cx = McxtRef::from_raw(g.cx);
        let mut rs = RsDistinct::new(cx, GroupKeys::for_set(g, set), budget, grouped);
        if !g.dvalued.is_null() {
            rs.visit_values(opt_slice(g.dvalued, g.dvalued_words as usize));
        }
        GroupOwned::new(cx, DistinctWrap { cx, rs, emitting_bytes: Cell::new(None) })
    }
}
impl DistinctWrap {
    pub(crate) unsafe fn add_key(&mut self, slot: u32, key: &[u8]) -> Result<(), sift_host::SiftError> {
        unsafe { self.cx.switch(|| self.rs.add_key(slot, key)) }
    }
    pub(crate) unsafe fn add_dkey(&mut self, slot: u32, key: &CSiftBytes) -> Result<(), sift_host::SiftError> {
        unsafe { self.add_key(slot, opt_slice(key.buf.cast(), key.len as usize)) }
    }
}
pub(crate) unsafe fn dist_finish_d(
    g: &mut CSiftAggGroup,
    index: SetIndex,
    refresh_budget: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = &*g.set_ptr(index.ordinal() as usize);
        let grouped = set.nk > 0;
        let Some(dist) = &set.dstate.dist else { return Ok(()) };
        let d = &raw mut (*dist.0.cast::<GroupBox<DistinctWrap>>().as_ptr()).value;
        if refresh_budget {
            let budget = crate::group::dist::dist_set_budget(g, set);
            (*d).rs.set_budget(budget);
        }
        // The spill callback reads the charge while the counter is borrowed for emission.
        let charge = &(*d).emitting_bytes;
        let result = (*d).rs.finish_all(charge, &mut |slot, output| match output {
            DistinctOutput::Group(pfx, cnt) => {
                if !grouped || dist_valued(g, slot) {
                    return Ok(());
                }
                let mut state = ptr::null_mut();
                dist_group_state(
                    g,
                    &mut *g.set_ptr(index.ordinal() as usize),
                    pfx.as_ptr(),
                    pfx.len() as u32,
                    &mut state,
                )?;
                if slot < g.ndist() as u32 {
                    let agg_i = g.daggs()[slot as usize] as usize;
                    let acc = state.add(*g.off.add(agg_i) as usize).cast::<Acc>();
                    (*acc).v0 = (*acc).v0.wrapping_add(cnt);
                }
                crate::spill::group_ops::sift_rs_group_spill_if_over(g)
            }
            DistinctOutput::Value(key) => try_value_visit_one(g, index, slot, key.as_ptr()),
        });
        charge.set(None);
        result
    }
}
unsafe fn try_value_visit_one(
    g: &mut CSiftAggGroup,
    index: SetIndex,
    slot: u32,
    k: *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = &mut *g.set_ptr(index.ordinal() as usize);
        let agg_idx = g.daggs()[slot as usize] as usize;
        let a = (*g.spec).calls.as_ptr().add(agg_idx);
        let (acc, valp) = if set.nk == 0 {
            (set.plain.add(agg_idx), k)
        } else {
            let mut plen = 0u32;
            sift_pg_base::guard::copy_opt(k, (&raw mut plen).cast::<u8>(), size_of::<u32>());
            let mut state = ptr::null_mut();
            let st = dist_group_state(g, set, k.add(size_of::<u32>()), plen, &mut state);
            st?;
            (state.add(*g.off.add(agg_idx) as usize).cast::<Acc>(), k.add(size_of::<u32>() + plen as usize))
        };
        let mut x = 0i64;
        sift_pg_base::guard::copy_opt(valp.add(1), (&raw mut x).cast::<u8>(), size_of::<i64>());
        if agg_class_of_oid((*a).arg.typid) == SAGG_C_F64 {
            let d = f64::from_bits(x as u64);
            let nan = crate::host::nan_rule(crate::abi::inline::sift_agg_nan_op(&*a) as usize);
            if crate::abi::inline::agg_exact_float() {
                let sum = nan
                    .add((*acc).row_sum(), d)
                    .ok_or_else(|| crate::abi::inline::fold_error(sift_abi::acc::FoldErr::FloatOverflow))?;
                (*acc).set_f64(sum);
            } else {
                (*acc).add_f64(d, nan);
            }
        } else {
            let s = ((i128::from((*acc).v1)) << 64) | i128::from((*acc).v0);
            let sum = s.wrapping_add(i128::from(x));
            (*acc).v0 = sum as u64;
            (*acc).v1 = (sum >> 64) as i64;
        }
        (*acc).n += 1;
        if set.nk > 0 {
            return crate::spill::group_ops::sift_rs_group_spill_if_over(g);
        }
        Ok(())
    }
}
pub unsafe fn sift_r3_dist_flat_create(
    cx: *mut HostMemCtx,
    budget: u64,
    out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || crate::pipe::pg_exec::sift_du64_create(McxtRef::from_raw(cx.cast()), budget).cast(),
            |value| *out = value,
        )
    }
}
pub unsafe fn sift_r3_dist_flat_add_u64(
    flat: *mut c_void,
    vals: *const u64,
    n: u32,
    done_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        super::direct::try_out(
            || {
                u64::from(crate::pipe::pg_exec::sift_du64_add(
                    &mut *flat.cast(),
                    crate::guard::opt_slice(vals, n as usize),
                ))
            },
            |value| *done_out = value as u32,
        )
    }
}
pub unsafe fn sift_r3_dist_flat_move(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let flat_p = set.get(g).dstate.flat.add(slot as usize);
        let d = group_dist_dist_of(g, set)?;
        let mut result = Ok(());
        super::direct::try_pg(|| {
            crate::pipe::pg_exec::sift_du64_each(&*(*flat_p).cast(), |v| {
                if result.is_ok() {
                    result = d.add_key(slot, &v.to_ne_bytes());
                }
            })
        })?;
        result?;
        group_dist_note_peak(core::ptr::from_mut(g).cast());
        let res = super::direct::try_pg(|| {
            crate::common::free_owned_handle((*flat_p).cast::<crate::pipe::pg_exec::CSiftDistinctU64>());
        });
        *flat_p = ptr::null_mut();
        *set.get(g).dstate.flat_moved.add(slot as usize) = true;
        res
    }
}
