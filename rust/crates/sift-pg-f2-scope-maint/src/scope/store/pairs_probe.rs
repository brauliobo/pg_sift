use super::host_palloc;
use crate::cube::object::part_at;

use core::mem::size_of;

use super::types::{CGenMap, sift_pg_gen_map_init};
use crate::cube::abi::{SiftPartGidxMapC, SiftScopeMergeSrcC, SiftScopeMetaC, SiftScopePartMapEntryC};
pub use crate::f2::scope::store::common::CSiftScopePartMapEntry;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
const _: () = assert!(size_of::<SiftPartGidxMapC>() == 12);
const _: () = assert!(size_of::<SiftScopeMergeSrcC>() == 32);
pub(crate) use super::pair_pages_rt::pair_bytes;
#[cfg(feature = "testing")]
use super::pair_pages_rt::sift_f2b_hook_pair_fold_run;

/* ---- 1. pairs.c ---- */
pub extern "C" fn sift_f2s_int_type(oid: u32) -> bool {
    oid == INT2OID || oid == INT4OID || oid == INT8OID
}
#[cfg(feature = "testing")]
pub unsafe extern "C" fn sift_f2s_pair_fold(pm: *const sift_abi::handles::SiftScopePairMap, begin: bool) {
    unsafe { sift_f2b_hook_pair_fold_run(&*pm.cast::<crate::f2::cube::abi::SiftScopePairMapC>(), begin) };
}
pub(crate) use super::pair_pages_rt::sift_f2b_hook_pair_attach_run as sift_rs_f2b_pair_attach;
pub(crate) use super::pair_pages_rt::sift_f2b_hook_pair_share_run as sift_rs_f2b_pair_share;
pub(crate) struct FuseParts<'a> {
    parts: &'a [SiftScopePartMapEntryC],
    index: CGenMap,
}
impl<'a> FuseParts<'a> {
    pub(crate) unsafe fn new(parts: &'a [SiftScopePartMapEntryC]) -> Result<Self, sift_host::SiftError> {
        let mut index = CGenMap::default();
        unsafe {
            sift_pg_gen_map_init(&mut index, (parts.len() as u32).max(1))?;
        }
        for (i, p) in parts.iter().enumerate() {
            if p.part_gen != 0 {
                unsafe {
                    index.insert(p.part_gen, i as u32);
                }
            }
        }
        Ok(Self { parts, index })
    }
    pub(crate) unsafe fn build_source(
        &self,
        m: &SiftScopeMetaC,
        out: &mut SiftScopeMergeSrcC,
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            *out = SiftScopeMergeSrcC { meta: m, ..Default::default() };
            let np = m.hdr.nparts;
            if np == 0 {
                return Ok(());
            }
            let mut map: Vec<SiftPartGidxMapC> = Vec::with_capacity(np as usize);
            let (mut shift0, mut contig) = (0u32, true);
            for j in 0..np {
                let e = part_at(m, j)?;
                let Some(pe) = self
                    .index
                    .find(e.part_gen)
                    .and_then(|i| self.parts.get(i as usize))
                    .filter(|p| p.ngranules == e.ngranules)
                else {
                    return super::pg_leaf::sift_pg_invariant_fail(
                        c"scope fused build: part missing from manifest".as_ptr(),
                    );
                };
                map.push(SiftPartGidxMapC {
                    local_base: e.base_granule_idx,
                    ngranules: e.ngranules,
                    global_base: pe.base_granule_idx,
                });
                if pe.base_granule_idx < e.base_granule_idx {
                    contig = false;
                } else if j == 0 {
                    shift0 = pe.base_granule_idx - e.base_granule_idx;
                } else if pe.base_granule_idx - e.base_granule_idx != shift0 {
                    contig = false;
                }
            }
            if contig {
                out.gidx_shift = shift0;
            } else {
                sift_host::sort::sort_unstable_by_key(&mut map[..], |x| x.local_base);
                let pg_map = host_palloc(map.len() * size_of::<SiftPartGidxMapC>(), false)? as *mut SiftPartGidxMapC;
                {
                    sift_pg_base::guard::write_slice(pg_map, map.as_ref());
                    out.part_gidx_map = pg_map.cast();
                    out.npart_gidx_map = np;
                }
            }
            Ok(())
        }
    }
}
pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_cleanup_run as sift_rs_f2b_fuse_par_cleanup;
pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_leader_run as sift_rs_f2b_fuse_par_leader;
pub(crate) use super::fuse_rt::sift_f2b_hook_fuse_par_worker_run as sift_rs_f2b_fuse_par_worker;
