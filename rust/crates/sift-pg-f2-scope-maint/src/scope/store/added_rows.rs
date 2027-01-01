pub use crate::f2::consts::SIFT_F2S_SRC_CACHED_SLAB;
use crate::scope::store::over::core::{CSiftF2ScopeCell, CSiftScopeNewest, span_empty};
use crate::scope::store::structs::ScopeHandle;
use core::cmp::Reverse;

use core::mem::size_of;
use core::ptr;
use sift_abi::heap::{sift_down, sift_up};
const ADDED_MAX_MAX: usize = 4096;
const SIFT_F2S_OWN_IN_MAX: usize = 65536;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2ScopeAdded {
    pub time: i64,
    pub src: u32,
    pub g: u32,
    pub row: u32,
    pub pad: u32,
}
const _: () = assert!(size_of::<CSiftF2ScopeAdded>() == 24);

use super::pg::{sift_pg_f2_key_set_bounds, sift_pg_f2_rel_key_info};
use super::query_rt::sift_pg_over_owns_any_fkeys as sift_f2b_hook_owns_any_fkeys;
use crate::scope::store::delta::rt::{
    sift_f2b_hook_added_cells_group, sift_f2b_hook_added_keyset_member_apply, sift_f2b_hook_added_keyset_member_pm,
};
/* ---- 1. added_keys.c ---- */
pub(crate) unsafe fn sift_rs_f2b_added_keyset(
    p: &crate::scope::store::structs::CScopeParts,
    mr: &super::types::CManifestRead,
    f: &[u64; 39],
    ks: &mut sift_pg_table::types::CF2KeySet,
    empty: &mut bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        *empty = false;
        let (mut nkey, mut key_col0) = (0, -1);
        sift_pg_f2_rel_key_info(f.as_ptr().cast(), &mut nkey, &mut key_col0);
        let sc = p.cfg();
        let (time_leaf, time_unit, member_leaf, added_span) =
            (sc.time_leaf, sc.time_unit, sc.member_leaf, p.added_span);
        let can_member_prune =
            nkey > 0 && key_col0 == member_leaf && !p.keys.is_empty() && p.nchanged == 0 && sc.mem.is_null();
        if nkey == 0 {
            return Ok(false);
        }
        if !added_span.all && time_leaf >= 0 && key_col0 == time_leaf {
            let unit = time_unit.max(1);
            if span_empty(added_span) {
                *empty = true;
                return Ok(false);
            }
            let has_lo = added_span.lo > i64::MIN;
            let lo_val = if has_lo {
                let mut lo = added_span.lo / unit;
                if added_span.lo % unit != 0 && added_span.lo < 0 {
                    lo -= 1;
                }
                lo
            } else {
                0
            };
            let has_hi = !added_span.hi_open;
            let hi_val = if has_hi {
                let mut hi = added_span.hi / unit;
                if added_span.hi % unit > 0 {
                    hi += 1;
                }
                hi - 1
            } else {
                0
            };
            if !has_lo && !has_hi {
                return Ok(false);
            }
            let mut ok = false;
            sift_pg_f2_key_set_bounds(
                sift_pg_base::pg::held(p.rel),
                f.as_ptr().cast(),
                time_leaf,
                has_lo,
                lo_val,
                has_hi,
                hi_val,
                ptr::from_mut(ks).cast(),
                &mut ok,
            )?;
            if !ok {
                *empty = true;
            }
            return Ok(ok);
        }
        if can_member_prune {
            let mut nmembers = 0u32;
            let member_ids = {
                let mut __ho_val = ptr::null();
                let output = &mut __ho_val;
                (sift_f2b_hook_added_keyset_member_pm(p, mr, &mut nmembers, output)).map(|()| __ho_val)
            }?;
            if member_ids.is_null() {
                return Ok(false);
            }
            let mut vals: Vec<i64> = Vec::new();
            let mut own_n = 0usize;
            let mut lo = i64::MAX;
            let mut hi = i64::MIN;
            for &m in sift_pg_base::guard::opt_slice(member_ids, nmembers as usize) {
                let owns = {
                    let mut __ho_val = false;
                    let output = &mut __ho_val;
                    (sift_f2b_hook_owns_any_fkeys(p, m, output)).map(|()| __ho_val)
                }?;
                if !owns {
                    continue;
                }
                lo = lo.min(m);
                hi = hi.max(m);
                if vals.len() < SIFT_F2S_OWN_IN_MAX {
                    vals.push(m);
                }
                own_n += 1;
            }
            let mut any = false;
            if own_n > 0 {
                sift_f2b_hook_added_keyset_member_apply(
                    p,
                    f,
                    member_leaf,
                    own_n <= SIFT_F2S_OWN_IN_MAX,
                    vals.as_slice(),
                    lo,
                    hi,
                    ks,
                    &mut any,
                )?;
            }
            *empty = !any;
            return Ok(any);
        }
        Ok(false)
    }
}
/* ---- 2. added.c ---- */
fn heap_offer(h: &mut Vec<i64>, cap: usize, t: i64) {
    if h.len() < cap {
        h.push(t);
        sift_up(h, i64::lt);
    } else if t > h[0] {
        h[0] = t;
        sift_down(h, 0, i64::lt);
    }
}
/// The keys of rows added since the summary was built, in their order.
pub fn added_keys(sc: &ScopeHandle) -> Vec<i64> {
    // SAFETY: the parts of an open scope list their edited and added keys; each key that was added has a pair of offsets.
    let mut keys: Vec<i64> = unsafe {
        let p = sc.parts();
        let edits = crate::guard::opt_slice(p.key_edits, p.nkey_edits as usize);
        let mut keys: Vec<_> = edits.iter().map(|e| e.key).collect();
        if let Some(a) = p.added.get().as_ref() {
            let n = a.nkeys as usize;
            let offsets = crate::guard::opt_slice(a.key_off, n + 1).windows(2);
            keys.extend(
                crate::guard::opt_slice(a.key_val, n)
                    .iter()
                    .zip(offsets)
                    .filter(|(_, rows)| rows[1] > rows[0])
                    .map(|(&key, _)| key),
            );
        }
        keys
    };
    keys.sort_unstable();
    keys.dedup();
    keys
}
pub unsafe fn sift_rs_f2b_added_top_ring(
    sc: &ScopeHandle,
    key: i64,
    ring: i32,
    n: u32,
    lo: i64,
    hi: i64,
) -> Result<Option<Vec<CSiftF2ScopeAdded>>, sift_host::SiftError> {
    unsafe {
        let p = sc.parts();
        let Some(a) = p.added.get().as_ref() else { return Ok(Some(Vec::new())) };
        if n == 0 {
            return Ok(Some(Vec::new()));
        }
        let (val, vnull) = if ring == 0 {
            (a.time, a.time_null)
        } else if ring > 0 && ring < p.cfg().nrings {
            (a.ring[ring as usize - 1], a.ring_null[ring as usize - 1])
        } else {
            return Ok(None);
        };
        if val.is_null() {
            return Ok(Some(Vec::new()));
        }
        let (run_first, src, g, row) = (a.run_first, a.src, a.g, a.row);
        let run_ids = super::over::rt::key_runs(p, a, key)?;
        let cap_n = n as usize;
        let mut heap: Vec<i64> = Vec::with_capacity(cap_n);
        let values = || {
            run_ids.iter().flat_map(|&run| {
                let (first, last) = {
                    let pair = run_first.add(run as usize);
                    (*pair, *pair.add(1))
                };
                let len = (last - first) as usize;
                let (vs, nulls) = (
                    crate::guard::opt_slice(val.add(first as usize), len),
                    crate::guard::opt_slice(vnull.add(first as usize), len),
                );
                (first..last).zip(vs.iter().zip(nulls))
            })
        };
        for (_, (&v, &is_null)) in values() {
            if is_null == 0 && v >= lo && v <= hi {
                heap_offer(&mut heap, cap_n, v);
            }
        }
        let cut = if heap.len() < cap_n { i64::MIN } else { heap[0] };
        let mut picked: Vec<CSiftF2ScopeAdded> = Vec::with_capacity((heap.len().max(1) + 16).min(ADDED_MAX_MAX));
        let mut overflowed = false;
        'outer: for (i, (&v, &is_null)) in values() {
            if is_null == 0 && v >= cut && v >= lo && v <= hi {
                if picked.len() == ADDED_MAX_MAX {
                    overflowed = true;
                    break 'outer;
                }
                let (s_val, g_val) = (*src.add(i as usize), *g.add(i as usize));
                let row_val = if (s_val & SIFT_F2S_SRC_CACHED_SLAB) != 0 { i } else { *row.add(i as usize) };
                picked.push(CSiftF2ScopeAdded { time: v, src: s_val, g: g_val, row: row_val, pad: 0 });
            }
        }
        if overflowed {
            return Ok(None);
        }
        sift_host::sort::sort_by_key(&mut picked, |a| Reverse(a.time));
        Ok(Some(picked))
    }
}
pub unsafe fn sift_rs_f2b_added_cells(
    sc: &ScopeHandle,
    rows: &[CSiftF2ScopeAdded],
    leaves: &[i32],
    cells: &mut [CSiftF2ScopeCell],
) -> Result<(), sift_host::SiftError> {
    assert_eq!(cells.len(), rows.len() * leaves.len());
    unsafe {
        let p = sc.parts;
        let n = rows.len();
        let mut order: Vec<*const CSiftF2ScopeAdded> = Vec::with_capacity(n);
        let mut as_rows: Vec<CSiftScopeNewest> = Vec::with_capacity(n);
        for k in 0..n {
            let rp = rows.as_ptr().add(k);
            order.push(rp);
            let r = &*rp;
            as_rows.push(CSiftScopeNewest { time: r.time, gidx: 0, row_ord: r.row });
        }
        sift_host::sort::sort_by_key(&mut order[..], |&ptr| {
            let r = &*ptr;
            (r.src, r.g)
        });
        let (cx, out_cx) = super::create_temp_allocset(c"sift scope added cells")?;
        let mut res = Ok(());
        for group in order.chunk_by(|a, b| (**a).src == (**b).src && (**a).g == (**b).g) {
            if let Err(err) = sift_f2b_hook_added_cells_group(
                &*p,
                sift_pg_base::pg::context(cx),
                sift_pg_base::pg::context(out_cx),
                &group,
                rows,
                &as_rows,
                leaves,
                cells,
            ) {
                res = Err(err);
                break;
            }
        }
        sift_pg_base::pg::mcxt::pg_mcxt_delete((cx).cast());
        res
    }
}
