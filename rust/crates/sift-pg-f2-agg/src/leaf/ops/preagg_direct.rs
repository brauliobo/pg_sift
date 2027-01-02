use crate::preagg::core::abi::{CSiftAggPreagg, CSiftPreaggReads};
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use core::ffi::c_int;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::acc::Acc;
use sift_abi::agg::{SAGG_AVG, SAGG_BOOL_AND, SAGG_BOOL_OR, SAGG_C_F64, SAGG_MAX, SAGG_MIN, SAGG_SUM};
use sift_abi::format::SIFT_PART_EXT_PREAGG;
use sift_abi::{PgBitmapset, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use sift_pg_agg_exec::misc::sift_agg_exact_float;
use sift_pg_base::pg::ast::{bms_iter, list_iter_ptr, list_len};
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::pg_try_call;
use sift_pg_f2_scope::preagg::common::{
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_GRANULE_LINKS, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_UNSETTLED_DV,
    SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART,
};
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::shared::CSiftPreaggStored;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf::{pg_list_nth, preaggregate};
const UNIT_NONE: u32 = 0;
const UNIT_WHOLE_PART: u32 = 1;
const UNIT_PER_GRANULE: u32 = 2;
const UNIT_SINGLE_GRAN: u32 = 3;
const SIFT_PREAGG_MAX_MEAS: i32 = 16;
const SIFT_F2_HOST_TABLE: u32 = 1;
const SIFT_CHUNK_HAS_OVERFLOW: u16 = 1 << 4;
const SIFT_GDESC_HAS_PREAGG: u16 = 1 << 1;
const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1 << 4;
const SIFT_DERIVED_BATCH_DV: u32 = 1 << 8;
const SIFT_DERIVED_PAYLOAD_SLICE: u32 = 1 << 13;
#[inline]
fn derived_is_slice(record: &SiftDerivedRecord) -> bool {
    (record.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}
#[inline]
fn derived_granule_span(record: &SiftDerivedRecord) -> u32 {
    if (record.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        1
    } else if derived_is_slice(record) {
        record.payload_slice >> 16
    } else {
        record.part.ngranules
    }
}
#[inline]
fn dv_current(record: &SiftDerivedRecord, desc: &sift_pg_f2_storage::storage::abi::SiftPartDesc) -> bool {
    (record.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
        && record.link.src_dv_gen
            == if desc.dv_blk == sift_abi::pg::INVALID_BLOCK_NUMBER { 0 } else { u64::from(desc.dv_gen) }
        && u64::from(record.link.src_ndead) == desc.ndead
}
pub(crate) fn record_unit(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    desc: &sift_pg_f2_storage::storage::abi::SiftPartDesc,
) -> u32 {
    if stored.granularity == SIFT_PREAGG_GRANULE as u32 || stored.has_lookup {
        return UNIT_PER_GRANULE;
    }
    if stored.granularity != SIFT_PREAGG_PART as u32 {
        return UNIT_NONE;
    }
    if derived_is_slice(record) {
        return UNIT_PER_GRANULE;
    }
    if ((record.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0 || (record.link.flags & SIFT_DERIVED_BATCH_DV) == 0)
        && record.granule == 0
        && derived_granule_span(record) == desc.ngranules
    {
        return if desc.ngranules == 1 { UNIT_SINGLE_GRAN } else { UNIT_WHOLE_PART };
    }
    if stored.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        return if record.part.ngranules == 1 && desc.ngranules == 1 { UNIT_SINGLE_GRAN } else { UNIT_PER_GRANULE };
    }
    if record.part.ngranules == 1 && desc.ngranules == 1 {
        return UNIT_SINGLE_GRAN;
    }
    if record.part.ngranules == 1 {
        return UNIT_WHOLE_PART;
    }
    if record.part.ngranules == desc.ngranules {
        return UNIT_PER_GRANULE;
    }
    UNIT_NONE
}
pub(crate) fn offer_reads_partials(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> bool {
    let Some(desc) = o.desc() else { return false };
    if o.record().gd.is_null() || stored.has_lookup || (record.link.flags & SIFT_DERIVED_PART_PARTIALS) == 0 {
        return false;
    }
    if derived_is_slice(record) {
        return true;
    }
    record_unit(stored, record, desc) == UNIT_WHOLE_PART
        && (stored.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
            || !dv_current(record, desc)
            || (record.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
}
pub(crate) fn record_covers_offer(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    o: &GranuleOffer<'_>,
) -> bool {
    let Some(desc) = o.desc() else { return false };
    let unit = record_unit(stored, record, desc);
    if o.record().gd.is_null() {
        unit == UNIT_WHOLE_PART || unit == UNIT_SINGLE_GRAN
    } else {
        unit == UNIT_PER_GRANULE || unit == UNIT_SINGLE_GRAN || offer_reads_partials(stored, record, o)
    }
}
pub(crate) fn dead_baked(stored: &CSiftPreaggStored, record: &SiftDerivedRecord, o: &GranuleOffer<'_>) -> bool {
    (record.link.flags & SIFT_DERIVED_BATCH_DV) != 0 || offer_reads_partials(stored, record, o)
}
pub(crate) fn stored_elem_record<'a>(
    stored: &'a mut CSiftPreaggStored,
    o: &GranuleOffer<'_>,
) -> Result<Option<&'a SiftDerivedRecord>, SiftError> {
    if stored.rejected {
        return Ok(None);
    }
    unsafe {
        if !o.record().gd.is_null() {
            return Ok(
                pg_try_call(|| crate::preagg::core::source_live::sift_preagg_elem_granule(Some(stored), o))?.as_ref()
            );
        }
        if stored.granularity != SIFT_PREAGG_PART as u32 {
            return Ok(None);
        }
        if !o.record().patch.is_null()
            && ((*o.record().patch.cast::<sift_f2_preagg::api_abi_types::CColDeltaGranMap>()).attnum_bloom
                & stored.att_bloom)
                != 0
        {
            return Ok(None);
        }
        let rec = pg_try_call(|| {
            crate::preagg::core::source_ledger::sift_preagg_stored_part(
                stored,
                o.desc().map_or(ptr::null(), ptr::from_ref).cast(),
            )
        })?;
        Ok(rec.as_ref().filter(|r| record_covers_offer(stored, r, o)))
    }
}
pub(crate) fn note_elem_hit(
    stored: Option<&mut CSiftPreaggStored>,
    o: &GranuleOffer<'_>,
    cube: c_int,
    stats: Option<&mut CSiftAggScanStats>,
) {
    let Some(stats) = stats else { return };
    let has_stored = stored.is_some();
    if let Some(st) = stored {
        crate::preagg::core::source_live::sift_preagg_stored_scan(Some(st));
        stats.derived_preagg_used = true;
        stats.derived_preagg_oid = unsafe { sift_pg_base::pg::RelFields::oid(&*st.index) };
        stats.derived_preagg_cube = cube as i16;
        stats.derived_preagg_cube_set = true;
    }
    if o.record().gd.is_null() {
        let ng = o.desc().map_or(0, |d| u64::from(d.ngranules));
        stats.grans_preagg += ng;
        if has_stored {
            stats.coverage.direct += ng;
        }
        super::two_level_storage::sift_f2pg_two_rstat_inc(0, 1);
    } else {
        stats.grans_preagg += 1;
        if has_stored {
            stats.coverage.direct += 1;
        }
    }
}
pub(crate) fn group_acc_of_f64_sum(hi: f64, lo: f64, n: i64) -> Acc {
    let mut acc = Acc { n, ..Acc::default() };
    if sift_agg_exact_float.load(Ordering::Relaxed) {
        acc.set_f64(hi + lo);
    } else {
        acc.fsum_put(hi);
        if !acc.fsum_has_nan() {
            acc.fsum_put(lo);
        }
    }
    acc
}
pub(crate) fn reads_for_aggs(
    cd: &CSiftPreaggCubeDesc,
    aggs: &[CSiftAggCall],
    meas_idx: &[c_int],
    nn_meas: c_int,
    has_bin: bool,
    has_dist: bool,
    per_fact: bool,
) -> CSiftPreaggReads {
    let mut reads = CSiftPreaggReads::default();
    reads.dist = if has_dist { !0u32 } else { 0 };
    reads.per_fact = per_fact;
    for (j, a) in aggs.iter().enumerate() {
        let meas = meas_idx[j];
        if (0..SIFT_PREAGG_MAX_MEAS).contains(&meas) {
            let bit = 1u32 << (meas as u32);
            reads.meas |= bit;
            if matches!(a.kind, SAGG_MIN | SAGG_MAX | SAGG_BOOL_OR | SAGG_BOOL_AND) {
                reads.minmax |= bit;
            }
            if matches!(a.kind, SAGG_SUM | SAGG_AVG) && crate::two::core::abi_ops::agg_class(a.arg.typid) == SAGG_C_F64
            {
                reads.float_sum |= bit;
            }
        }
    }
    if (0..SIFT_PREAGG_MAX_MEAS).contains(&nn_meas) {
        reads.meas |= 1u32 << (nn_meas as u32);
    }
    if has_bin && cd.bin_meas > 0 {
        reads.meas |= 1u32 << ((cd.bin_meas - 1) as u32);
    }
    reads
}
pub(crate) fn inputs_att_bloom(inputs: Option<&PgBitmapset>, store: &sift_pg_table::types::CSiftF2Store) -> u64 {
    let Some(inputs) = inputs else { return 0 };
    unsafe {
        let is_table = (*store.host).host_kind == SIFT_F2_HOST_TABLE as i32;
        let att_bit = |attnum: i16| -> u64 { if attnum > 0 { 1u64 << ((attnum as u32) & 63) } else { 0 } };
        let delta_att = |leaf: usize| -> i16 {
            if is_table { sift_pg_base::guard::opt_slice(store.leaf_attno, leaf + 1)[leaf] } else { (leaf + 1) as i16 }
        };
        let mut bloom = 0u64;
        for leaf in bms_iter(ptr::from_ref(inputs).cast()) {
            let lu = leaf as usize;
            bloom |= att_bit(delta_att(lu));
            let attno = sift_pg_base::guard::opt_slice(store.leaf_attno, lu + 1)[lu] as usize;
            let first = sift_pg_base::guard::opt_slice(store.att_first, attno + 1)[attno] as usize;
            bloom |= att_bit(delta_att(first));
        }
        bloom
    }
}
pub(crate) fn member_path<'a>(
    spec: &'a CSiftAggSpec,
    jmember: c_int,
) -> Result<Option<sift_pg_base::pg::borrow::PgRef<'a, PgList>>, SiftError> {
    unsafe {
        pg_try_call(|| {
            let m = pg_list_nth(spec.jmembers.cast::<PgList>().as_ref(), jmember - 1).as_ptr();
            let mut path = sift_pg_sys::pg::list_copy_tail(m.cast(), 3);
            if !path.is_null() {
                let plen = list_len(path.cast()) as i32;
                if plen > 0 {
                    let last = pg_list_nth(path.cast::<PgList>().as_ref(), plen - 1).as_ptr();
                    if !last.is_null()
                        && (*last.cast::<sift_pg_sys::pg::Node>()).type_ == sift_pg_sys::pg::NodeTag::T_Const
                    {
                        path = sift_pg_sys::pg::list_truncate(path, plen - 1);
                    }
                }
            }
            sift_pg_base::pg::borrow::PgRef::from_raw(path.cast())
        })
    }
}
pub(crate) fn veto_reason<'a>(veto: Option<&'a PgList>, oid: u32) -> Option<&'a core::ffi::CStr> {
    let veto = veto?;
    unsafe {
        for entry in list_iter_ptr::<PgList>(ptr::from_ref(veto).cast()) {
            let first = pg_list_nth(entry.as_ref(), 0).as_ptr().cast::<sift_pg_sys::pg::Integer>();
            if !first.is_null() && (*first).ival as u32 == oid {
                let second = pg_list_nth(entry.as_ref(), 1).as_ptr().cast::<sift_pg_sys::pg::String>();
                if !second.is_null() && !(*second).sval.is_null() {
                    return Some(core::ffi::CStr::from_ptr((*second).sval));
                }
            }
        }
    }
    None
}
pub(crate) fn chunks_has_overflow(hdr: Option<&sift_abi::PgNode>, col: c_int) -> bool {
    let Some(hdr) = hdr else { return false };
    if col < 0 {
        return false;
    }
    unsafe {
        let idx = (col + 1) as usize;
        let hdr_bytes = sift_pg_base::guard::opt_slice(
            hdr.as_ptr().cast::<u8>(),
            16 + (idx + 1) * core::mem::size_of::<sift_host::sift_abi_types::SiftChunkRef>(),
        );
        let ch = &sift_pg_base::guard::opt_slice(
            hdr_bytes[16..].as_ptr().cast::<sift_host::sift_abi_types::SiftChunkRef>(),
            idx + 1,
        )[idx];
        (ch.flags & SIFT_CHUNK_HAS_OVERFLOW) != 0
    }
}
pub(crate) fn f2_rel_inline_ok(o: &GranuleOffer<'_>) -> bool {
    let rec = o.record();
    let Some(desc) = o.desc() else { return false };
    if rec.gd.is_null() || (desc.ext_flags & SIFT_PART_EXT_PREAGG) == 0 {
        return false;
    }
    unsafe {
        if ((*rec.gd).flags & SIFT_GDESC_HAS_PREAGG) == 0 {
            return false;
        }
        let rel = &*rec.rel;
        let relkind = (*(*rel.as_ptr().cast::<sift_pg_sys::pg::RelationData>()).rd_rel).relkind as u8;
        if relkind == b'i' {
            let r = sift_pg_f2_storage::storage::root::rel::rel::sift_f2_rel(rel.as_ptr());
            if !r.is_null() && (*r).spec.preagg_decl.is_null() {
                return false;
            }
        }
        true
    }
}
pub(crate) fn pg_bind_single_pred(
    spec: &sift_abi::handles::SiftAggSpec,
    fidx: c_int,
) -> Result<Option<preaggregate::Kind>, SiftError> {
    unsafe {
        use preaggregate::{AggSpecNvec, Kind};
        let mut eb = SiftErrBuf::default();
        let (st, info) = AggSpecNvec::new(9, ptr::null_mut(), ptr::null_mut(), spec.as_ptr()).with_status(&mut eb);
        if st != SiftStatus::Ok {
            return Err(sift_pg_base::guard::err_from_buf(st, &eb));
        }
        let mut clause = vec![0u8; info.value0 as usize];
        let expr = pg_list_nth(info.arg1.cast::<PgList>().as_ref(), fidx).as_ptr();
        let bound = pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_clause_bind(
                sift_pg_base::pg::mcxt_current().cast(),
                expr.cast(),
                spec.as_ptr().cast(),
                clause.as_mut_ptr().cast(),
            )
        })?;
        if !bound {
            return Ok(None);
        }
        let (st, predicate) = Kind::new(1, 2, 0, 0, clause.as_mut_ptr().cast()).with_status(&mut eb);
        if st != SiftStatus::Ok {
            return Err(sift_pg_base::guard::err_from_buf(st, &eb));
        }
        Ok((predicate.index0 == 1).then_some(predicate))
    }
}
pub(crate) fn agg_preagg_spec(pa: &CSiftAggPreagg) -> &CSiftAggSpec {
    unsafe { &*pa.spec }
}
