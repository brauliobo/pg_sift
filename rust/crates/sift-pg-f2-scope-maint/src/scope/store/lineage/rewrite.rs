use crate::cube::abi::Section;
use crate::cube::abi::{Record, SiftEntRoutePartTripleC, SiftEntRoutePartsHdrC};
use crate::cube::out::ScopeOut;
use crate::f2::consts::SIFT_ENT_ROUTE_PARTS_MAGIC;
use crate::scope::store::handoff_rt::{
    copy_stream_bytes, sift_f2b_hook_ent_route_invariant, sift_f2b_hook_ent_route_rewrite_hdr,
    sift_f2b_hook_handoff_plan_swaps,
};
use crate::scope::store::lineage::remap::CSiftScopeGenSwap;
use core::mem::size_of;
use core::ptr;
fn resolve_gen(swaps: &[CSiftScopeGenSwap], mut gen_id: u64) -> u64 {
    for _ in 0..swaps.len() {
        let mut moved = false;
        for sw in swaps {
            if sw.old_gen == gen_id {
                gen_id = sw.new_gen;
                moved = true;
                break;
            }
        }
        if !moved {
            break;
        }
    }
    gen_id
}
fn read_vec<T: Record + Default>(sec: Section<'_>, off: u64, n: usize) -> Result<Vec<T>, sift_host::SiftError> {
    let mut v = vec![T::default(); n];
    sec.read_slice(off, &mut v)?;
    Ok(v)
}
pub(crate) unsafe fn sift_rs_f2b_handoff_rewrite_ent_route(
    out: &mut dyn ScopeOut,
    old_sec: Section<'_>,
    plan: *const sift_pg_sys::pg::Plan,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut swaps_ptr = ptr::null();
        let mut nswaps = 0u32;
        let mut new_max_gen = 0u64;
        sift_f2b_hook_handoff_plan_swaps(plan.cast(), &mut swaps_ptr, &mut nswaps, &mut new_max_gen);
        let swaps = if nswaps > 0 && !swaps_ptr.is_null() {
            sift_pg_base::guard::opt_slice(swaps_ptr, nswaps as usize)
        } else {
            &[]
        };
        let mut base_len = 0u64;
        let mut has_parts = false;
        let hdr_size = {
            let mut __ho_val = 0u64;
            let output = &mut __ho_val;
            (sift_f2b_hook_ent_route_rewrite_hdr(out, old_sec, new_max_gen, &mut base_len, &mut has_parts, output))
                .map(|()| __ho_val)
        }?;
        if hdr_size == 0 {
            return copy_stream_bytes(out, old_sec, 0, old_sec.len());
        }
        if base_len > hdr_size {
            copy_stream_bytes(out, old_sec, hdr_size, base_len - hdr_size)?;
        }
        if !has_parts {
            return Ok(());
        }
        let ph: SiftEntRoutePartsHdrC = old_sec.read(base_len)?;
        let gens_off = base_len + size_of::<SiftEntRoutePartsHdrC>() as u64;
        let triples_off = gens_off + u64::from(ph.nparts) * size_of::<u64>() as u64;
        let np = ph.nparts as usize;
        let old_gens: Vec<u64> = read_vec(old_sec, gens_off, np)?;
        let mapped: Vec<u64> = old_gens.iter().map(|&g| resolve_gen(swaps, g)).collect();
        let mut new_gens = mapped.clone();
        new_gens.sort_unstable();
        new_gens.dedup();
        let mut old_to_new = Vec::with_capacity(np);
        for &mg in &mapped {
            match new_gens.binary_search(&mg) {
                Ok(idx) => old_to_new.push(idx as u32),
                Err(_) => {
                    return sift_f2b_hook_ent_route_invariant(c"handoff ent_route: resolved part_gen missing".as_ptr());
                }
            }
        }
        let nent = ph.nentries as usize;
        let mut triples: Vec<SiftEntRoutePartTripleC> = read_vec(old_sec, triples_off, nent)?;
        for t in &mut triples {
            if t.part_idx >= ph.nparts {
                return sift_f2b_hook_ent_route_invariant(c"handoff ent_route: part_idx out of range".as_ptr());
            }
            t.part_idx = old_to_new[t.part_idx as usize];
        }
        triples.sort_unstable();
        triples.dedup();
        let out_ph = SiftEntRoutePartsHdrC {
            magic: SIFT_ENT_ROUTE_PARTS_MAGIC,
            nparts: new_gens.len() as u32,
            nentries: triples.len() as u32,
            pad: 0,
        };
        out.put_all(&[out_ph])?;
        out.put_all(&new_gens)?;
        out.put_all(&triples)?;
        out.pad()
    }
}
pub(crate) use crate::scope::store::handoff_rt::sift_f2b_hook_handoff_build_object_run as sift_rs_f2b_handoff_build_object;
pub(crate) use crate::scope::store::handoff_rt::sift_f2b_hook_handoff_rewrite_mpost_run as sift_rs_f2b_handoff_rewrite_mpost;
