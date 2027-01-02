use super::array::ScanArray;
use crate::preagg::scope::CSiftKeyDict;
use crate::source::pred::CColView;
use crate::views::ColumnViews;
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use core::ptr::NonNull;
use sift_abi::HostMemCtx;
use sift_abi::agg::{SAGG_C_DATUM, SAGG_C_TEXT};
use sift_abi::ffi::CSiftArrayLayout;
use sift_pg_agg_exec::abi::spec::CSiftAggPipe;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::vet::CSiftAggVet;
use sift_pg_agg_exec::filter_eval::CSiftClause;
use sift_pg_agg_exec::group::abi::CSiftAggGroup;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftStrView, CSiftVec, CSiftVecParts};
pub(crate) use sift_pg_base::abi::consts::SIFT_AGG_SCORE_ATTNO;
use sift_pg_base::pg::PgMemCtx;
use sift_pg_base::pg::gateway::palloc_aligned_in_checked;
use sift_pg_f2_storage::storage::l0::zone_verdict::{SiftColDef, SiftZone};
use sift_pg_table::col::api::SiftColSchema;
use sift_vec::{VEC_LEN, VEC_WORDS};
pub(crate) const SIFT_AGG_MAX_MAP_LAYOUTS: usize = 8;
pub(crate) use sift_pg_f2_storage::storage::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
pub(crate) const SIFT_EL_PAYLOAD_GRANULE_DECODES: c_int = 0;
pub(crate) const SIFT_EL_PAYLOAD_COL_FILLS: c_int = 1;
pub(crate) const SIFT_EL_REJECTED_GRANULES_SKIPPED: c_int = 2;
pub(crate) const SIFT_EL_FILTER_GATED_SKIPS: c_int = 3;
pub(crate) use crate::consts::{AGG_DCAP_BLOCK, AGG_DCAP_COUNT, AGG_DCAP_DIST, AGG_DCAP_FILTER, AGG_DCAP_GROUP};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMember {
    pub group: c_int,
    pub key: c_int,
    pub name: *const c_char,
    pub len: u32,
    pub key_datum: *mut sift_abi::handles::Varlena,
    pub path: *mut sift_abi::PgNode,
    pub numeric_match: *const sift_pg_sys::pg::Const,
    pub doc_att: i16,
    pub length: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDocCacheEntry {
    pub tid: u64,
    pub att: i16,
    pub isnull: bool,
    pub jb: *mut sift_pg_sys::pg::Jsonb,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggMapLayout {
    pub group_leaf: c_int,
    pub len_ptr: *const i64,
    pub lay: CSiftArrayLayout,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggBin {
    pub key: c_int,
    pub bin: [u64; 3],
    pub src: *const CSiftVec,
    pub out: *mut i64,
    pub nulls: *mut u64,
    pub vec: CSiftVec,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggCol {
    pub leaf: c_int,
    pub attno: c_int,
    pub scale: c_int,
    pub json: bool,
    pub jtype: bool,
    pub jsonb_cast: bool,
    pub jint: bool,
    pub jbase: u8,
    pub typid: u32,
    pub cls: u32,
    pub nan_ok: bool,
    pub vec: CSiftVec,
    pub buf: *mut u8,
    pub valid: [u64; VEC_WORDS],
    pub nan: [u64; VEC_WORDS],
    pub key_only: bool,
    pub dict_caps: u8,
    pub kdict: CSiftKeyDict,
    pub def: *const SiftColDef,
    pub typlen: i16,
    pub typbyval: bool,
    pub bare: bool,
    pub is_table: bool,
    pub lane: bool,
    pub member_key: bool,
    pub stage: u8,
    pub jmember: c_int,
    pub member: *const CAggMember,
    pub member_dict: usize,
    pub member_dict_gen: u64,
    pub member_code: u32,
    pub gates: u64,
    pub fcol_used: bool,
    pub ungated: bool,
    pub fclause_reads: u64,
    pub non_filter_use: bool,
}
sift_pg_base::from_zeros!(CAggCol);
impl CAggCol {
    #[inline]
    pub(crate) fn set_valid(&mut self, i: usize) {
        self.valid[i >> 6] |= 1u64 << (i & 63);
    }
    #[inline]
    pub(crate) fn member_ref(&self) -> Option<(&CAggMember, &[u8])> {
        // SAFETY: `member` is null or points to a live `CAggMember` whose `name` holds `len` bytes.
        unsafe {
            let m = self.member.as_ref()?;
            Some((m, sift_pg_base::guard::opt_slice(m.name.cast::<u8>(), m.len as usize)))
        }
    }
    #[inline]
    pub(crate) fn write_val<T: Copy>(&mut self, i: usize, val: T) {
        unsafe { core::ptr::write_unaligned(self.vec.data_mut_ptr().cast::<T>().add(i), val) };
    }
}
/// Safe typed view of one row in a `CColView`.
#[derive(Clone, Copy)]
pub(crate) struct ColRow<'a> {
    pub(crate) isnull: bool,
    pub(crate) tag: u8,
    pub(crate) i: i64,
    pub(crate) f: f64,
    pub(crate) s: *const c_char,
    pub(crate) slen: u32,
    pub(crate) xpay: *const c_char,
    pub(crate) xplen: u32,
    pub(crate) bytes: &'a [u8],
    pub(crate) xpay_bytes: Option<&'a [c_char]>,
}
/// Safe typed window `off..off + n` over a `CColView`.
#[derive(Clone, Copy)]
pub(crate) struct ColWindow<'a> {
    pub(crate) isnull: &'a [bool],
    pub(crate) tag: Option<&'a [u8]>,
    pub(crate) i: &'a [i64],
    pub(crate) f: &'a [f64],
    pub(crate) keyp: Option<&'a [bool]>,
    pub(crate) s: &'a [*const c_char],
    pub(crate) slen: &'a [u32],
    pub(crate) dcode: &'a [u32],
}
impl<'a> ColRow<'a> {
    #[inline]
    pub(crate) fn at(v: &'a CColView, r: usize, default_tag: u8) -> Self {
        unsafe {
            let isnull = v.isnull.is_null() || *v.isnull.add(r);
            let tag = if v.tag.is_null() { default_tag } else { *v.tag.add(r) };
            let (xpay, xplen) =
                if v.xpay.is_null() { (core::ptr::null(), 0) } else { (*v.xpay.add(r), *v.xplen.add(r)) };
            let xpay_bytes = (!xpay.is_null()).then(|| sift_pg_base::guard::opt_slice(xpay, xplen as usize));
            let i = if !isnull && !v.i.is_null() { *v.i.add(r) } else { 0 };
            let f = if !isnull && !v.f.is_null() { *v.f.add(r) } else { 0.0 };
            let (s, slen, bytes) = if !isnull && !v.s.is_null() && !v.slen.is_null() {
                let (s, slen) = (*v.s.add(r), *v.slen.add(r));
                (s, slen, sift_pg_base::guard::opt_slice(s.cast(), slen as usize))
            } else {
                (core::ptr::null(), 0, &[][..])
            };
            Self { isnull, tag, i, f, s, slen, xpay, xplen, bytes, xpay_bytes }
        }
    }
}
impl<'a> ColWindow<'a> {
    #[inline]
    pub(crate) fn of(v: &'a CColView, off: usize, n: usize) -> Self {
        use sift_pg_base::guard::opt_slice as sl;
        unsafe {
            let win = |p: *const u32| if p.is_null() { &[][..] } else { sl(p.add(off), n) };
            Self {
                isnull: if v.isnull.is_null() { &[] } else { sl(v.isnull.add(off), n) },
                tag: (!v.tag.is_null()).then(|| sl(v.tag.add(off), n)),
                i: if v.i.is_null() { &[] } else { sl(v.i.add(off), n) },
                f: if v.f.is_null() { &[] } else { sl(v.f.add(off), n) },
                keyp: (!v.keyp.is_null()).then(|| sl(v.keyp.add(off), n)),
                s: if v.s.is_null() { &[] } else { sl(v.s.add(off), n) },
                slen: win(v.slen),
                dcode: win(v.dcode),
            }
        }
    }
}
pub(crate) type RaiseMask = Option<Box<[u64; VEC_WORDS]>>;
#[derive(Debug)]
pub struct CAggRaises {
    pub(crate) cols: Vec<RaiseMask>,
    pub kept: CSiftBatchSel,
    pub uncast: CSiftBatchSel,
    pub rows: [u64; VEC_WORDS],
    pub r#where: [u64; VEC_WORDS],
}
pub use sift_pg_f2_storage::storage::build::scan::types::SIFT_BATCH_HAS_COL_DELTA;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct F2ScanBatch {
    pub views: *const CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const c_void,
    pub n: c_int,
    pub batch_flags: u32,
    pub load_leaves: Option<unsafe fn(*mut c_void, *const c_int, c_int, *const u64, c_int)>,
    pub load_elems: Option<unsafe fn(*mut c_void, c_int, *const u16, c_int)>,
    pub leaf_zone: Option<unsafe fn(*mut c_void, c_int, *mut SiftZone, *mut u32) -> bool>,
    pub load_ctx: *mut c_void,
}
impl F2ScanBatch {
    pub(crate) fn columns(&self, ncols: usize) -> ColumnViews<'_> {
        unsafe { sift_pg_base::guard::opt_slice(self.views.cast(), ncols) }
    }
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CAggDerived {
    pub d: *const u8,
    pub src: *const CSiftVec,
    pub cond: [*const CSiftVec; 4],
    pub prefix: *const CAggDerived,
    pub pg: *const u8,
    pub pgin: [*const CSiftVec; 256],
    pub out_vec: CSiftVec,
    pub _pad_out: [u8; 520],
}
pub(super) struct CAggSliceFill<'a, 'batch> {
    pub s: *mut CAggScan<'a>,
    pub views: ColumnViews<'batch>,
    pub score: &'batch [f32],
    pub tid: &'batch [u64],
    pub part_gen: u64,
    pub off: c_int,
    pub n: c_int,
    pub cx: *mut HostMemCtx,
}
/// A column as the fold of another executor reads it: `CSiftAggFoldCol`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFoldCol {
    pub attno: c_int,
    pub leaf: c_int,
    pub cls: c_int,
    pub scale: c_int,
}
sift_pg_base::from_zeros!(CFoldCol);
#[derive(Debug, Default)]
pub struct ScanSchema<'a> {
    schema: Option<&'a SiftColSchema>,
    first: Option<&'a [c_int]>,
}
impl<'a> ScanSchema<'a> {
    pub fn new(schema: Option<&'a SiftColSchema>, first: &'a [c_int]) -> Self {
        Self { schema, first: Some(first) }
    }
    pub(crate) fn from_store(store: &sift_pg_table::types::CSiftF2Store) -> Self {
        unsafe {
            Self::new(
                store.schema.cast::<SiftColSchema>().as_ref(),
                sift_pg_base::guard::opt_slice(store.att_first.add(1), store.natts as usize),
            )
        }
    }
    pub(crate) fn from_meta(meta: &super::pg_scan::CF2ScanRelMeta) -> Self {
        unsafe { Self::new(meta.schema.as_ref(), sift_pg_base::guard::opt_slice(meta.first.add(1), meta.natts)) }
    }
    pub fn first_leaf(&self, attno: c_int) -> Option<c_int> {
        self.first?.get(usize::try_from(attno).ok()?.checked_sub(1)?).copied()
    }
    pub fn defs(&self) -> &[SiftColDef] {
        self.schema.map_or(&[], SiftColSchema::cols)
    }
    pub fn def(&self, leaf: c_int) -> Option<&SiftColDef> {
        self.defs().get(usize::try_from(leaf).ok()?)
    }
    pub fn ncols(&self) -> usize {
        self.defs().len()
    }
}
#[derive(Debug, Default)]
pub(crate) struct DocCache {
    pub entries: Option<NonNull<CAggDocCacheEntry>>,
    pub len: c_int,
    pub capacity: c_int,
    pub last_tid: Option<u64>,
}
#[repr(align(64))]
#[derive(Debug)]
pub struct CAggScan<'a> {
    pub spec: &'a CSiftAggSpec,
    pub group: Option<NonNull<CSiftAggGroup>>,
    pub rows: Option<&'a sift_abi::handles::SiftAggRows>,
    pub emit: Option<sift_pg_agg_exec::abi::win_topn::ScanEmit>,
    pub emit_arg: *mut c_void,
    pub into: Option<&'a sift_abi::handles::SiftAggGroup>,
    pub(crate) stats: NonNull<CSiftAggScanStats>,
    pub vet: CSiftAggVet,
    pub rows_rel: Option<&'a sift_abi::HostRel>,
    pub rows_snap: Option<&'a sift_abi::HostSnap>,
    pub reread: CSiftAggVet,
    pub members: bool,
    pub preagg: Option<&'a sift_abi::handles::SiftAggPreagg>,
    pub cols: ScanArray<CAggCol>,
    pub scope_member_col: Option<usize>,
    pub keyvec: ScanArray<*mut CSiftVec>,
    pub argvec: ScanArray<*mut CSiftVec>,
    pub bins: ScanArray<CAggBin>,
    pub derived: ScanArray<CAggDerived>,
    pub is_table: bool,
    pub host: Option<&'a sift_abi::HostRel>,
    pub bq: Option<&'a sift_abi::handles::SiftAggBoolQual>,
    pub bq_uncast: Option<&'a sift_abi::handles::SiftAggBoolQual>,
    pub bs: CSiftBatchSel,
    pub read_again: [u64; VEC_WORDS],
    pub shortcuts: u32,
    pub count_only: bool,
    pub minmax_only: bool,
    pub visible_part: usize,
    pub visible_gen: u64,
    pub vis: crate::stats::vis::VisMap,
    pub(crate) stat: Option<&'a mut crate::stats::colstat::AggColStat>,
    pub schema: ScanSchema<'a>,
    pub star: Option<&'a sift_abi::handles::SiftAggStarRun>,
    pub pipe: Option<NonNull<CSiftAggPipe>>,
    pub fact: ScanArray<*const CSiftVec>,
    pub tidvec: CSiftVec,
    pub gate: Option<&'a CSiftClause>,
    pub shared_batch: bool,
    pub router: Option<&'a sift_abi::handles::SiftScopeRouter>,
    pub all_visible: bool,
    pub plan_fenced: bool,
    pub scan: Option<&'a sift_abi::HostIndexScan>,
    pub store_scan: Option<&'a sift_abi::handles::SiftStoreScan>,
    pub unsatisfiable: bool,
    pub leaves: ScanArray<c_int>,
    pub recheck: sift_pg_agg_exec::abi::spec::HybridRecheck,
    pub recheck_arg: *mut c_void,
    pub fold_cols: ScanArray<CFoldCol>,
    pub gate_clause: ScanArray<CSiftClause>,
    pub has_gated_args: bool,
    pub fclause_provable: u64,
    pub batch_filter_all_true: u64,
    pub cur_batch: Option<NonNull<F2ScanBatch>>,
    pub batch_gen: u64,
    pub(crate) doc_cache: DocCache,
    pub map_lay_views: usize,
    pub map_lay_n: c_int,
    pub map_lay: [CAggMapLayout; SIFT_AGG_MAX_MAP_LAYOUTS],
    pub par: Option<&'a sift_abi::handles::SiftAggParScan>,
    pub pin: Option<&'a sift_abi::handles::SiftAggPinRun>,
    pub grans: sift_pg_table::types::CSiftF2GranCounts,
    pub grans0: u64,
    // Children of `cx` come first: a context is deleted before its parent.
    pub map_lay_cx: Option<PgMemCtx<'a>>,
    pub batch_cx: Option<PgMemCtx<'a>>,
    pub cx: Option<PgMemCtx<'a>>,
}
impl<'a> CAggScan<'a> {
    #[inline]
    pub(crate) fn batch_cx(&self) -> Option<&HostMemCtx> {
        self.batch_cx.as_ref().map(PgMemCtx::mcxt)
    }
    pub(crate) fn scope_member(&self) -> Option<&CSiftVec> {
        self.scope_member_col.map(|i| &self.cols[i].vec)
    }
    pub(crate) fn set_visible_part(&mut self, part: Option<&sift_pg_base::abi::CSiftPartDesc>) {
        self.visible_part = part.map_or(0, |d| core::ptr::from_ref(d).addr());
        self.visible_gen = part.map_or(0, |d| d.part_gen);
    }
    pub(crate) fn visible_generation(&self, generation: u64) -> bool {
        self.visible_part != 0 && self.visible_gen == generation
    }

    /// # Safety
    /// The statistics belong to this scan and stay writable throughout its lifetime.
    pub fn init_at<'m>(
        slot: &'m mut core::mem::MaybeUninit<Self>,
        spec: &'a CSiftAggSpec,
        stats: Option<NonNull<CSiftAggScanStats>>,
    ) -> Result<&'m mut Self, sift_host::SiftError> {
        let stats = stats.ok_or_else(|| sift_host::SiftError::invariant("aggregate scan requires statistics"))?;
        let at = slot.as_mut_ptr();
        // SAFETY: all fields other than the spec and statistics admit zero.
        unsafe {
            at.write_bytes(0, 1);
            (&raw mut (*at).spec).write(spec);
            (&raw mut (*at).stats).write(stats);
            Ok(&mut *at)
        }
    }
    /// Reads the spec without its scope weights from here on, and returns the spec as it was.
    ///
    /// # Safety
    /// The current memory context outlives the reads of the new spec.
    pub(crate) fn drop_scope_weights(&mut self) -> Result<&'a CSiftAggSpec, sift_host::SiftError> {
        let mut unit = *self.spec;
        unit.scope_weights = core::ptr::null();
        let copy = sift_pg_base::pg::mem::alloc_typed::<CSiftAggSpec>(1, false)?;
        // SAFETY: a new allocation for one spec, which the caller keeps.
        let unit = unsafe {
            copy.write(unit);
            &*copy
        };
        Ok(core::mem::replace(&mut self.spec, unit))
    }
    pub(crate) fn index_scan(&self) -> Result<&'a sift_abi::HostIndexScan, sift_host::SiftError> {
        self.scan.ok_or_else(|| sift_host::SiftError::invariant("this scan reads no index"))
    }
    pub(crate) fn host(&self) -> Result<&'a sift_abi::HostRel, sift_host::SiftError> {
        self.host.ok_or_else(|| sift_host::SiftError::invariant("this scan has no relation"))
    }
}
sift_pg_base::from_zeros!(CAggBin, CAggDerived);
const _: () = {
    assert!(size_of::<CAggMember>() == 56);
    assert!(offset_of!(CAggMember, doc_att) == 48);
    assert!(offset_of!(CAggMember, length) == 50);
    assert!(size_of::<CAggBin>() == 120);
    assert!(offset_of!(CAggBin, vec) == 56);
    assert!(size_of::<CAggMapLayout>() == 48);
    assert!(size_of::<CAggDocCacheEntry>() == 24);
    assert!(size_of::<CAggCol>() == 760);
    assert!(offset_of!(CAggCol, vec) == 32);
    assert!(offset_of!(CAggCol, valid) == 104);
    assert!(offset_of!(CAggCol, kdict) == 624);
    assert!(offset_of!(CAggCol, stage) == 687);
    assert!(offset_of!(CAggCol, gates) == 728);
    assert!(offset_of!(CAggCol, non_filter_use) == 752);
    assert!(size_of::<F2ScanBatch>() == 88);
    assert!(offset_of!(F2ScanBatch, n) == 48);
    assert!(offset_of!(F2ScanBatch, batch_flags) == 52);
    assert!(offset_of!(F2ScanBatch, load_leaves) == 56);
    assert!(offset_of!(F2ScanBatch, leaf_zone) == 72);
    assert!(offset_of!(F2ScanBatch, load_ctx) == 80);
    assert!(size_of::<CAggDerived>() == 2696);
    assert!(offset_of!(CAggDerived, out_vec) == 2112);
};
#[inline]
pub(crate) const fn col_dict_ok(c: &CAggCol) -> bool {
    c.cls == SAGG_C_TEXT
        && !c.json
        && (c.dict_caps & (AGG_DCAP_GROUP | AGG_DCAP_DIST | AGG_DCAP_FILTER | AGG_DCAP_COUNT)) != 0
        && (c.dict_caps & AGG_DCAP_BLOCK) == 0
}
#[inline]
pub(crate) fn ensure_col_buf(cx: &HostMemCtx, c: &mut CAggCol) -> Result<NonNull<u8>, sift_host::SiftError> {
    if c.buf.is_null() {
        let elem_sz = if c.cls == SAGG_C_TEXT || c.cls == SAGG_C_DATUM || c.json {
            size_of::<CSiftStrView>()
        } else {
            size_of::<i64>()
        };
        let bytes = VEC_LEN * elem_sz + SIFT_VEC_PAD;
        c.buf = palloc_aligned_in_checked(cx.as_ptr(), bytes, SIFT_VEC_ALIGN, false)?.cast();
    }
    NonNull::new(c.buf.cast()).ok_or_else(|| sift_host::SiftError::invariant("missing aggregate column buffer"))
}
#[inline]
pub(crate) fn mark_raise_bit(raises: &mut RaiseMask, i: usize) {
    let mask = raises.get_or_insert_with(|| Box::new([0; VEC_WORDS]));
    mask[i >> 6] |= 1u64 << (i & 63);
}
crate::scan::pg_safe_fns! {
    pub(crate) fill_scan_tidvec(s: &mut CAggScan<'_>, tid: &[u64], off: usize, n: usize,) -> Result<(), sift_host::SiftError> => {
    {
        let slice = tid
            .get(off..off + n)
            .ok_or_else(|| sift_host::SiftError::invariant("missing aggregate row identifiers"))?;
        sift_pg_base::guard::copy_opt(slice.as_ptr(), s.tidvec.data_mut_ptr().cast::<u64>(), n);
        s.tidvec = CSiftVec::from_parts(CSiftVecParts {
            len: n as u16,
            all_valid: true,
            dense: true,
            r#type: sift_abi::agg::SVEC_I64,
            ..s.tidvec.parts()
        })?;
    }
    Ok(())
    };
}
