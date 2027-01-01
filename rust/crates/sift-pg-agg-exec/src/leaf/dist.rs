use crate::abi::par::SIFT_BUDGET_HASH_MEM;
use crate::abi::spec::CSiftAggCall;
use crate::common::agg_class_of_oid;
use crate::consts::SAGG_C_F64;
use crate::distinct::exact::{DistinctFullStats, DistinctOutput, RsDistinct};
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
pub struct DistinctWrap {
    cx: McxtRef<'static>,
    own: *mut SiftRsOwned,
    rs: RsDistinct,
    emitting_bytes: Cell<Option<u64>>,
}
pub unsafe fn sift_distinct_bytes(d: *const DistinctWrap) -> u64 {
    unsafe { (*d).emitting_bytes.get().unwrap_or_else(|| (*d).rs.bytes_used()) }
}
pub unsafe fn sift_distinct_count(d: *const DistinctWrap, slot: u32) -> u64 {
    unsafe { (*d).rs.count_of(slot) }
}
pub unsafe fn sift_distinct_set_budget(d: *mut DistinctWrap, b: u64) {
    unsafe { (*d).rs.set_budget(b) }
}
pub unsafe fn sift_distinct_reset(d: *mut DistinctWrap) {
    unsafe { (*d).rs.reset() }
}
pub unsafe fn sift_distinct_free(d: *mut DistinctWrap) {
    unsafe {
        if let Some(d) = d.as_ref() {
            sift_rs_owned_drop(d.own);
        }
    }
}
pub unsafe fn sift_distinct_stats(d: *const DistinctWrap) -> *const DistinctFullStats {
    unsafe { (*d).rs.stats() }
}
#[derive(Debug)]
pub struct FusedSpillWrap {
    cx: McxtRef<'static>,
    own: *mut SiftRsOwned,
    pub(crate) rs: RsFusedSpill,
}
impl FusedSpillWrap {
    /// Gives `rs` to `cx`, where it stays until `sift_fused_spill_free` or a reset.
    pub(crate) unsafe fn create(cx: McxtRef<'static>, rs: RsFusedSpill) -> Result<*mut Self, sift_host::SiftError> {
        unsafe {
            let (wrap, own) = pg_own_box(cx.as_ptr(), Self { cx, own: ptr::null_mut(), rs })?;
            (*wrap).own = own;
            Ok(wrap)
        }
    }
    pub(crate) unsafe fn put(&mut self, gkey: &[u8], val: u64, mask: u64) -> Result<(), sift_host::SiftError> {
        self.cx.switch(|| unsafe { self.rs.put(gkey, val, mask) })
    }
}
pub unsafe fn sift_fused_spill_free(fs: *mut c_void) {
    unsafe {
        if let Some(fs) = fs.cast::<FusedSpillWrap>().as_ref() {
            sift_rs_owned_drop(fs.own);
        }
    }
}
pub unsafe fn sift_fused_spill_stats(
    fs: *const FusedSpillWrap,
    puts: *mut u64,
    bytes: *mut u64,
    parts: *mut u64,
    peak: *mut u64,
) {
    unsafe {
        let stats = (*fs).rs.stats();
        *puts += stats.records;
        *bytes += stats.bytes;
        *parts += stats.passes;
        *peak = stats.peak_bytes.max(*peak);
    }
}
#[inline]
fn pack_hash(ik: &CSiftInlineKey16) -> u64 {
    sift_ht::hash1(ik.u64s[0] ^ sift_ht::hash1(ik.u64s[1]))
}
pub(crate) unsafe fn try_bytes_put_raw(
    k: &mut CSiftBytes,
    src: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { crate::distinct::key::append(k, crate::guard::opt_slice(src, len as usize)) }
}
unsafe fn dkey_append_vec(k: *mut CSiftBytes, v: *const CSiftVec, r: u16) -> Result<(), sift_host::SiftError> {
    unsafe {
        if !crate::distinct::key::vector(&mut *k, &*v, u32::from(r), ptr::null())? {
            return Ok(());
        }
        super::direct::try_pg(|| {
            crate::vexpr::dkey::sift_dkey_vec(k, v.cast_mut(), u64::from(r) as u32, ptr::null());
        })
    }
}
pub unsafe fn dkey_append_row(
    g: &mut CSiftAggGroup,
    a: *const CSiftAggCall,
    j: i32,
    argvec: *const *mut CSiftVec,
    r: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        dkey_append_vec(&raw mut g.dkey, *argvec.add(j as usize), r)?;
        let nx = (*a).nxcols;
        if nx > 0 {
            let mut base = 2 * (*g.spec).calls.count();
            for ii in 0..j as usize {
                base += (&*g.spec).calls[ii].nxcols;
            }
            for c in 0..nx {
                dkey_append_vec(&raw mut g.dkey, *argvec.add((base + c) as usize), r)?;
            }
        }
        Ok(())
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
        let d = group_dist_dist_of(g, g.set_ptr(set.ordinal() as usize))?;
        dist_add_raw(d.cast(), slot, buf.cast(), len)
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
    out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let grouped = set.nk > 0;
        let cx = McxtRef::from_raw(g.cx);
        let mut rs = RsDistinct::new(cx, GroupKeys::for_set(g, set), budget, grouped);
        if !g.dvalued.is_null() {
            rs.visit_values(opt_slice(g.dvalued, g.dvalued_words as usize));
        }
        let (wrap, own) =
            pg_own_box(g.cx, DistinctWrap { cx, own: ptr::null_mut(), rs, emitting_bytes: Cell::new(None) })?;
        (*wrap).own = own;
        *out = wrap.cast();
        Ok(())
    }
}
pub unsafe fn sift_r3_dist_add_raw(
    d: *mut c_void,
    slot: u32,
    key: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { dist_add_raw(d.cast(), slot, key, len) }
}
pub(crate) unsafe fn dist_add_raw(
    d: *mut DistinctWrap,
    slot: u32,
    key: *const u8,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let w = &mut *d;
        w.cx.switch(|| w.rs.add_key(slot, opt_slice(key, len as usize)))
    }
}
pub unsafe fn sift_r3_dist_add_u64(d: *mut c_void, slot: u32, val: u64) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_dist_add_raw(d, slot, (&raw const val).cast(), size_of::<u64>() as u32) }
}
pub unsafe fn sift_r3_dist_add_dkey(
    d: *mut c_void,
    slot: u32,
    k: *const CSiftBytes,
) -> Result<(), sift_host::SiftError> {
    unsafe { dist_add_dkey(d, slot, k) }
}
pub(crate) unsafe fn dist_add_dkey(
    d: *mut c_void,
    slot: u32,
    k: *const CSiftBytes,
) -> Result<(), sift_host::SiftError> {
    unsafe { dist_add_raw(d.cast(), slot, (*k).buf.cast(), (*k).len) }
}
pub(crate) unsafe fn dist_finish_d(g: &mut CSiftAggGroup, index: SetIndex) -> Result<(), sift_host::SiftError> {
    unsafe {
        let set = &*g.set_ptr(index.ordinal() as usize);
        let grouped = set.nk > 0;
        let d = set.dstate.dist.cast::<DistinctWrap>();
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
            || crate::pipe::pg_exec::sift_du64_create(cx.cast(), budget).cast(),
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
            || u64::from(crate::pipe::pg_exec::sift_du64_add(flat.cast(), vals.cast_mut(), n)),
            |value| *done_out = value as u32,
        )
    }
}
struct FlatMoveCtx {
    d: *mut c_void,
    slot: u32,
    err: Option<sift_host::SiftError>,
}
unsafe extern "C" fn move_value_cb(arg: *mut c_void, v: u64) {
    unsafe {
        let c = &mut *arg.cast::<FlatMoveCtx>();
        if c.err.is_none()
            && let Err(e) = sift_r3_dist_add_u64(c.d, c.slot, v)
        {
            c.err = Some(e);
        }
    }
}
pub unsafe fn sift_r3_dist_flat_move(
    g: &mut CSiftAggGroup,
    set: SetIndex,
    slot: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let d = group_dist_dist_of(g, g.set_ptr(set.ordinal() as usize))?;
        let flat_p = set.get(g).dstate.flat.add(slot as usize);
        let mut ctx = FlatMoveCtx { d: d.cast(), slot, err: None };
        super::direct::try_pg(|| {
            crate::pipe::pg_exec::sift_du64_each(
                (*flat_p).cast(),
                (move_value_cb as *const ()).cast(),
                (&raw mut ctx).cast(),
            )
        })?;
        if let Some(e) = ctx.err {
            return Err(e);
        }
        group_dist_note_peak(core::ptr::from_mut(g).cast());
        let res = super::direct::try_pg(|| {
            crate::pipe::pg_exec::sift_du64_free((*flat_p).cast());
        });
        *flat_p = ptr::null_mut();
        *set.get(g).dstate.flat_moved.add(slot as usize) = true;
        res
    }
}
