use sift_pg_base::zero::FromZeros;
pub(crate) mod input_locks;
pub mod journal;
pub(crate) mod key_index;
pub(crate) mod key_probe;
pub(crate) mod one_hop;
pub(crate) mod pair_scan;
use crate::host::{p_bms_free, p_list_free};
use crate::scope::store::cfg::structs::{CScopeCfgFull, CScopeKeyDecl};
use crate::scope::store::pg::phase_stats::gate_scope_deltas;
use crate::scope::store::pg::{access, host_try_copy};
use crate::scope::store::pg::{reads, storage};
use crate::scope::store::{mem_replace, pairs_probe};
use crate::shared::{CSiftPartTailView, CSiftPartitionEntry};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::{LockMode, OpenRel, frame};
use sift_pg_col::scope::decl::sift_rs_scope_path_index;
use sift_pg_f2_storage::manifest::col_delta::chain::chain_touches;
#[repr(C)]
pub(crate) struct ScopeRelFull {
    pub schema: *mut c_char,
    pub name: *mut c_char,
    pub a: *mut c_char,
    pub b: *mut c_char,
    pub index_name: *mut c_char,
}
#[repr(C)]
pub(crate) struct ScopeSpecFull {
    pub key_name: *mut c_char,
    pub fk: *mut c_char,
    pub rel: ScopeRelFull,
    pub joined: *const ScopeRelFull,
    pub via: *const ScopeRelFull,
    pub cols: *mut c_void,
    pub max_multiplicity: f64,
    pub text: *mut c_char,
}
#[repr(C)]
pub(crate) struct ScopeSpecsPrefix {
    pub n: i32,
    pub _pad: i32,
    pub s: [*const ScopeSpecFull; 4],
}
#[derive(Copy, Clone)]
pub(crate) struct AttrMeta {
    pub(crate) attnum: i16,
    pub(crate) typid: u32,
    pub(crate) collation: u32,
    pub(crate) byval: bool,
    pub(crate) len: i16,
    pub(crate) align: i8,
}
impl AttrMeta {
    pub(crate) fn of(rel: &HostRel, attnum: i16) -> Result<Self, sift_host::SiftError> {
        // SAFETY: an open relation has a descriptor, and the column is one of it.
        unsafe {
            let desc = sift_pg_sys::pg_relation_desc(rel.as_ptr().cast());
            if attnum < 1 || i32::from(attnum) > sift_pg_sys::pg_tupdesc_natts(desc) {
                return Err(sift_host::SiftError::invariant(format!("a scope relation has no column {attnum}")));
            }
            let att = sift_pg_sys::pg_tupdesc_full_attr(desc, (attnum - 1) as usize);
            Ok(Self {
                attnum,
                typid: sift_pg_sys::pg_att_type(att),
                collation: sift_pg_sys::pg_att_collation(att),
                byval: sift_pg_sys::pg_att_byval(att),
                len: sift_pg_sys::pg_att_len(att),
                align: att.cast::<u8>().byte_add(sift_pg_sys::pg_layout().att_align).cast::<i8>().read(),
            })
        }
    }
}
pub(crate) fn index_oids(rel: &HostRel) -> Result<Vec<u32>, sift_host::SiftError> {
    let mut list = ptr::null_mut();
    // SAFETY: the relation is open, and the list is this function's.
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            storage::sift_f2s_pg_relation_get_index_list(rel.as_ptr(), &raw mut list, err)
        })?;
        let oids = sift_pg_base::pg::ast::list_iter_oid(list.cast()).collect();
        p_list_free(sift_pg_base::pg::borrow::PgRef::from_raw(list.cast()));
        Ok(oids)
    }
}
/* ---- BMS to Bloom & Delta Chain Overlap ---- */
#[inline]
pub(crate) fn sift_pg_w5b_bms_to_bloom(attrs: Option<sift_pg_base::pg::borrow::PgRef<'_, sift_abi::PgNode>>) -> u64 {
    let bloom = sift_pg_agg_plan::plan::cte::leaf::bitmap_members(attrs).into_iter().fold(0, |bits, bit| {
        bits | sift_f2_manifest::cd_att_bit((bit as i32 + crate::abi::consts::FIRST_LOW_INVALID_HEAP_ATT) as i16)
    });
    p_bms_free(attrs);
    bloom
}
pub unsafe extern "C" fn sift_rs_f2b_delta_overlap_cb(
    rel: *mut HostRel,
    entry: *const CSiftPartitionEntry,
    tail: *const CSiftPartTailView,
    version: u64,
    arg: *mut c_void,
) -> bool {
    let bloom = unsafe { core::ptr::read_unaligned(arg.cast::<u64>()) };
    let mut chain: crate::shared::CSiftColDeltaChain = FromZeros::new_zeroed();
    let mut ok = false;
    unsafe {
        frame::pg_rs_call(rel, |eb| {
            host_try_copy(eb, || {
                let mut prune: crate::shared::CSiftColDeltaPrune = FromZeros::new_zeroed();
                prune.attnum_bloom = bloom;
                ok = crate::host::sift_col_delta_read_captured_chain(
                    rel.cast(),
                    entry.cast(),
                    tail.cast(),
                    version,
                    &prune,
                    &raw mut chain,
                );
            })
        });
    }
    if !ok {
        return false;
    }
    let overlaps = unsafe { chain_touches(&chain, bloom) };
    unsafe { crate::host::sift_col_delta_chain_free(&raw mut chain) };
    overlaps
}
pub(crate) fn sift_pg_w5b_deltas_clear_ex(
    rel: Option<&HostRel>,
    version: u64,
    mut bloom: u64,
    gated: bool,
    clear_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    if gated {
        unsafe { gate_scope_deltas() }?;
    }
    let mut a_u2: u64 = 0;
    let mut a_u4: u64 = 0;
    sift_pg_base::guard::call_host(|err| unsafe {
        access::sift_f2s_pg_struct_read_begin(
            rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
            ptr::null_mut(),
            (&raw mut bloom).cast(),
            1,
            version,
            &raw mut a_u2,
            &raw mut a_u4,
            err,
        )
    })?;
    *clear_out = a_u4 == 0;
    Ok(())
}
/* ---- Pair Relations / Keymap Open / Build Pairs Leads ---- */
/// A relation with the pairs of two columns, and the unique index of these pairs.
pub(crate) struct PairRel {
    pub(crate) rel: OpenRel,
    pub(crate) a: i16,
    pub(crate) b: i16,
    pub(crate) btree: u32,
}
impl PairRel {
    /// The relation of a scope key: its pairs of a member and a key, or one of the two hops of a joined one.
    /// `None` for a table whose pairs have no unique index.
    ///
    /// # Safety
    /// The declaration is one of the index.
    pub(crate) unsafe fn find(
        heap: &HostRel,
        index: &HostRel,
        spec: *const CScopeKeyDecl,
        hop: i32,
    ) -> Result<Option<Self>, sift_host::SiftError> {
        // SAFETY: the caller answers for the declaration, and the relation comes open.
        let (rel, a, b, btree) = unsafe { sift_rs_scope_path_index(heap, index, &*spec.cast(), hop) }?;
        Ok(rel.filter(|_| btree != 0).map(|rel| Self { rel, a, b, btree }))
    }
    /// As [`Self::find`], for a declaration that was accepted.
    ///
    /// # Safety
    /// The declaration is one of the index.
    pub(crate) unsafe fn open(
        heap: &HostRel,
        index: &HostRel,
        spec: *const CScopeKeyDecl,
        hop: i32,
    ) -> Result<Self, sift_host::SiftError> {
        // SAFETY: the caller answers for the declaration.
        unsafe { Self::find(heap, index, spec, hop) }?
            .ok_or_else(|| sift_host::SiftError::invariant("the pairs of a scope key have no unique index"))
    }
    pub(crate) fn index(&self) -> Result<OpenRel<sift_pg_base::pg::IndexRel>, sift_host::SiftError> {
        Ok(OpenRel::<sift_pg_base::pg::IndexRel>::open(self.btree, LockMode::ACCESS_SHARE)?.locked_to_commit())
    }
    /// # Safety
    /// `what` is a string.
    pub(crate) unsafe fn check_types(&self, what: *const c_char) -> Result<(), sift_host::SiftError> {
        let (a, b) = (AttrMeta::of(&self.rel, self.a)?.typid, AttrMeta::of(&self.rel, self.b)?.typid);
        if crate::scope::store::pg::phase_stats::sift_pg_w4_pair_types(a, b) {
            return Ok(());
        }
        // SAFETY: the caller answers for the string.
        sift_pg_base::guard::call_host(|err| unsafe { access::sift_f2s_pg_error_w5b_check_pair_types(what, err) })
    }
}
/// Whether the pairs come from one index of integers that starts with the member, and the rows of their relation.
///
/// # Safety
/// The configuration is one of the index.
pub(crate) fn pairs_lead(
    heap: &HostRel,
    index: &HostRel,
    sc: &CScopeCfgFull,
) -> Result<(bool, f64), sift_host::SiftError> {
    // SAFETY: the caller answers for the configuration.
    unsafe {
        let pairs = PairRel::open(heap, index, sc.spec, 0)?;
        let native = (*sc.spec).joined.is_null()
            && mem_replace::sift_f2s_mem_map(sc.mem.cast::<mem_replace::CSiftF2Mem>().as_ref()).is_null();
        let integer = pairs_probe::sift_f2s_int_type(AttrMeta::of(&pairs.rel, pairs.a)?.typid);
        let leads = key_index::leading_column(&*pairs.index()?).is_some_and(|(column, _)| column == pairs.a);
        let rows = sift_pg_sys::pg_pg_class_tuples(sift_pg_sys::pg_relation_class(pairs.rel.as_ptr().cast()));
        Ok((native && integer && leads, f64::from(rows)))
    }
}
#[inline]
pub(crate) unsafe fn sift_pg_key_map_open_rel(
    heap: &HostRel,
    ix: *mut HostRel,
    spec: *const sift_abi::handles::SiftAggSpec,
    write: bool,
    out: &mut *mut sift_pg_base::abi::engine::CSiftKeyMap,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sub = if heap.as_ptr() == ix.cast() { 13 } else { 12 };

        crate::scope::store::pg::pg_open_keymap_rel(
            sub,
            heap,
            &*ix.cast::<sift_abi::HostRel>(),
            spec.cast::<sift_abi::handles::SiftAggSpec>().as_ref(),
            true,
            write,
            &mut *out,
            None,
        )
    }
}
pub(super) unsafe fn scope_specs(rel: *mut sift_abi::HostRel) -> *const ScopeSpecsPrefix {
    let mut specs = ptr::null_mut();
    unsafe { reads::sift_f2s_pg_scope_specs_w6a_validate_index_shape(rel, &raw mut specs) };
    specs.cast()
}
/// Scope `ord` as the index declares it, none when it has fewer.
pub(crate) fn declared_scope(index: &HostRel, ord: i32) -> Result<Option<&CScopeKeyDecl>, sift_host::SiftError> {
    // SAFETY: the relation cache keeps the declarations of an open index.
    unsafe {
        let specs = sift_pg_base::pg::guard(|| scope_specs(index.as_ptr()))?.as_ref();
        let declared = specs.map_or(&[][..], |specs| &specs.s[..specs.n as usize]);
        Ok(declared.get(ord as usize).and_then(|spec| spec.cast::<CScopeKeyDecl>().as_ref()))
    }
}
