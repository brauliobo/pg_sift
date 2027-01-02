use super::abi::SiftScopeMetaC;
use crate::f2::consts::{SIFT_SCOPEREF_ACTIVE, SIFT_SMETA_CLUSTERED, SIFT_SMETA_OPEN_LAZY_TOPK};
use crate::scope::store::chunk::tree_types::CScopeChunkReader;
use core::ffi::{CStr, c_int};
use core::mem::MaybeUninit;
use core::ptr;
use sift_abi::pg::{BOOLOID, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftManifestScopeRef;
use sift_host::SiftError;
use sift_pg_base::pg::guard;
use sift_pg_sys::pg::{
    IndexGetRelation, Int16GetDatum, Int32GetDatum, PointerGetDatum, RelationGetRelationName, RelationGetRelid,
    ReleaseSysCache, ReturnSetInfo, SearchSysCache1, SysCacheIdentifier, cstring_to_text, table_close, table_open,
    tuplestore_putvalues,
};

const ACCESS_SHARE_LOCK: c_int = 1;
const SIFT_API_BM25: u32 = 0;
const SIFT_API_SCOPE: u32 = 5;
const SIFT_API_PROJ: u32 = 3;
const SIFT_API_PREAGG: u32 = 4;
const SIFT_FORMAT2_MAJOR: u16 = 2;

fn inspect_row(
    rsi: &mut ReturnSetInfo,
    rel: &HostRel,
    base: Option<&HostRel>,
    sref: &SiftManifestScopeRef,
    section_sizes: bool,
) -> Result<(), SiftError> {
    let mut m = MaybeUninit::<SiftScopeMetaC>::zeroed();
    // SAFETY: `rel`, `rsi`, and `sref` are valid PostgreSQL values; `sift_scope_meta_close` runs on all paths.
    unsafe {
        let (bytes, mm_blob_len, em_len, mm_null, opened) = guard(|| {
            let part = crate::host::sift_part_open(rel.as_ptr(), sref.header_blk, sref.meta_gen, 0);
            let ok = crate::scope::store::cow::api::sift_f2_scope_open_part(
                rel.as_ptr(),
                part.cast(),
                m.as_mut_ptr().cast(),
                SIFT_SMETA_OPEN_LAZY_TOPK,
            );
            if !ok {
                return (0u64, 0u64, 0u64, false, false);
            }
            let meta = &*m.as_ptr();
            let mut total = (*part).hdr().stream_bytes;
            let (mut mm_blob, mut em_l, mut mm_n) = (0u64, 0u64, false);
            if !meta.chunk_reader.is_null() {
                let pk = &*meta.chunk_reader.cast::<CScopeChunkReader>();
                mm_blob = pk.monthmap.blob_len;
                em_l = pk.em_len;
                mm_n = pk.cow.is_null() && meta.monthmap.len() > 0;
                total = if !pk.cow.is_null() {
                    (*pk.cow).len
                } else if pk.nextents > 0 {
                    (*pk.sec.cast::<crate::cube::abi::SiftScopeSectionC>()).len()
                } else {
                    total
                };
                for ext in sift_pg_base::guard::opt_slice(pk.extents, pk.nextents as usize) {
                    total += ext.len;
                }
            }
            (total, mm_blob, em_l, mm_n, true)
        })?;
        if !opened {
            let rname = CStr::from_ptr(RelationGetRelationName(rel.as_ptr().cast())).to_string_lossy();
            return Err(SiftError::corrupt_index(format!(
                "the summary of scope {} of \"{rname}\" is not readable",
                sref.scope_ord
            )));
        }
        let mut topk_keys = 0i32;
        if !section_sizes {
            if let Err(e) = super::delta::patch::sift_rs_f2a_inspect_roots_with_ring(&*m.as_ptr(), &mut topk_keys) {
                super::route_api::object::sift_scope_meta_close(m.as_mut_ptr());
                return Err(e);
            }
        }
        Ok(guard(|| {
            let meta = &*m.as_ptr();
            if section_sizes {
                let mut vals = [
                    Int16GetDatum(sref.scope_ord as i16),
                    meta.monthmap.len() as usize,
                    mm_blob_len as usize,
                    meta.entity_month.len() as usize,
                    em_len as usize,
                ];
                let mut nulls = [false, false, mm_null, false, false];
                tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
            } else {
                let specs = sift_pg_agg_plan::plan::pb::exports::sift_scope_specs(rel)
                    .cast::<sift_pg_agg_plan::plan::fuse::scope::CScopeSpecsHead>();
                let no_name = specs.is_null() || c_int::from(sref.scope_ord) >= (*specs).n;
                let no_cur = match base {
                    Some(b) => {
                        !crate::scope::store::am_rt::sift_scope_am_current(b.as_ptr(), rel.as_ptr(), m.as_ptr().cast())
                    }
                    None => !crate::scope::store::cur_rt::pair_currency::sift_f2_scope_current(
                        rel.as_ptr(),
                        c_int::from(sref.scope_ord),
                    ),
                };
                let name_datum = if no_name {
                    0
                } else {
                    PointerGetDatum(cstring_to_text((*(*specs).s[usize::from(sref.scope_ord)]).key_name))
                };
                let mut vals = [
                    Int16GetDatum(sref.scope_ord as i16),
                    name_datum,
                    sref.header_blk as usize,
                    sref.meta_gen as usize,
                    meta.hdr.nkeys as usize,
                    Int32GetDatum(meta.hdr.nl0_slices as i32),
                    Int32GetDatum(meta.hdr.nl1_nodes as i32),
                    Int32GetDatum(meta.hdr.nkeys as i32),
                    Int32GetDatum(topk_keys),
                    bytes as usize,
                    Int32GetDatum(0),
                    usize::from((meta.hdr.flags & SIFT_SMETA_CLUSTERED) != 0),
                ];
                let mut nulls = [false, no_name, false, false, false, false, false, false, false, false, no_cur, false];
                tuplestore_putvalues(rsi.setResult, rsi.setDesc, vals.as_mut_ptr(), nulls.as_mut_ptr());
            }
            super::route_api::object::sift_scope_meta_close(m.as_mut_ptr());
        })?)
    }
}

pub fn scope_inspect(
    relid: u32,
    rows: &mut sift_pg_base::pg::sql_call::SetRows<'_>,
    section_sizes: bool,
) -> Result<(), SiftError> {
    const STYPES: [u32; 12] =
        [INT2OID, TEXTOID, INT8OID, INT8OID, INT8OID, INT4OID, INT4OID, INT4OID, INT4OID, INT8OID, INT4OID, BOOLOID];
    const ZTYPES: [u32; 5] = [INT2OID, INT8OID, INT8OID, INT8OID, INT8OID];
    let rsi = rows.as_ptr();
    // SAFETY: `rsi` is a live `ReturnSetInfo` initialized by `SqlCall::rows()`.
    guard(|| unsafe {
        let types = if section_sizes { ZTYPES.as_slice() } else { STYPES.as_slice() };
        crate::host::sift_api_check_desc(
            (*rsi).setDesc.cast(),
            types.as_ptr(),
            types.len() as c_int,
            types.len() as c_int,
        );
    })?;
    crate::host::sift_with_api_rel(relid, ACCESS_SHARE_LOCK, &mut |rel, am, major| {
        let rel_ptr = rel.as_ptr();
        let mut derived_base = [0u64; 8];
        let mut heap: *mut HostRel = ptr::null_mut();
        let mut vac_began = false;
        // SAFETY: `rel` is an open PostgreSQL relation held for the duration of `sift_with_api_rel`.
        unsafe {
            let res = (|| -> Result<(), SiftError> {
                if am == SIFT_API_BM25 {
                    let rname = CStr::from_ptr(RelationGetRelationName(rel_ptr.cast())).to_string_lossy();
                    return Err(SiftError::host_sqlstate(
                        sift_host::pg_consts::ERRCODE_WRONG_OBJECT_TYPE,
                        format!("\"{rname}\" is a sift index, which has no scopes"),
                    ));
                }
                let is_derived = matches!(am, SIFT_API_PROJ | SIFT_API_PREAGG | SIFT_API_SCOPE);
                let kind = if am == SIFT_API_SCOPE && major == SIFT_FORMAT2_MAJOR {
                    1
                } else if !is_derived && major == SIFT_FORMAT2_MAJOR {
                    2
                } else {
                    0
                };
                if kind == 1 {
                    let mut sref = SiftManifestScopeRef::default();
                    let (h, base_rel, has_ref) = guard(|| {
                        let heap_oid = IndexGetRelation(RelationGetRelid(rel_ptr.cast()), false);
                        let tup = SearchSysCache1(SysCacheIdentifier::RELOID, heap_oid as usize);
                        if tup.is_null() {
                            return (ptr::null_mut(), ptr::null_mut(), false);
                        }
                        ReleaseSysCache(tup);
                        let h = table_open(heap_oid, 0).cast::<HostRel>();
                        let b = crate::preagg::pdl::derived_bind::sift_derived_bind(h, rel_ptr);
                        derived_base.as_mut_ptr().cast::<sift_pg_f2_storage::host::CDerivedBase>().write(b);
                        let mut got = false;
                        if !b.rel.is_null() {
                            crate::host::sift_horizon_vacuum_read_begin(rel_ptr);
                            let storage = crate::scope::store::types::CScopeStorageFull {
                                base: b.rel.cast(),
                                summaries: rel_ptr.cast(),
                                summary_gen: 0,
                                publication_cost: 0,
                                build: ptr::null_mut(),
                            };
                            got = crate::scope::store::am_rt::sift_scope_am_ref(&storage, (&raw mut sref).cast());
                        }
                        (h, b.rel, got)
                    })?;
                    if h.is_null() {
                        return Err(SiftError::host_sqlstate(
                            sift_host::pg_consts::ERRCODE_UNDEFINED_TABLE,
                            "relation does not exist",
                        ));
                    }
                    heap = h;
                    vac_began = !base_rel.is_null();
                    if has_ref {
                        inspect_row(&mut *rsi, rel, base_rel.as_ref(), &sref, section_sizes)?;
                    }
                } else if kind == 2 {
                    let (refs, nref) = guard(|| {
                        let meta = crate::host::sift_col_meta_read(rel_ptr);
                        let mut nref: c_int = 0;
                        let refs = crate::host::sift_manifest_read_scopes(rel_ptr, &meta, &mut nref);
                        (refs, nref)
                    })?;
                    let refs_ptr: *const SiftManifestScopeRef = refs.cast();
                    for &sref in sift_pg_base::guard::opt_slice(refs_ptr, nref.max(0) as usize) {
                        if (sref.flags & SIFT_SCOPEREF_ACTIVE) != 0 {
                            inspect_row(&mut *rsi, rel, None, &sref, section_sizes)?;
                        }
                    }
                }
                Ok(())
            })();
            let close_res = guard(|| {
                if vac_began {
                    crate::host::sift_horizon_vacuum_read_end(rel_ptr);
                }
                if !heap.is_null() {
                    crate::preagg::pdl::derived_bind::sift_derived_base_close(derived_base.as_mut_ptr().cast(), heap);
                    table_close(heap.cast(), 0);
                }
            });
            res?;
            close_res?;
            Ok(())
        }
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2a_scope_inspect(
    fcinfo: *mut sift_abi::HostCallInfo,
    section_sizes: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    sift_pg_base::ffi_guard!(err, {
        // SAFETY: `fcinfo` is a live `FunctionCallInfo` with an OID argument at index 0.
        unsafe {
            let call = sift_pg_base::pg::CallArgs::args(&*fcinfo);
            let mut rows = call.rows()?;
            scope_inspect(call.value::<u32>(0), &mut rows, section_sizes)
        }
    })
}
