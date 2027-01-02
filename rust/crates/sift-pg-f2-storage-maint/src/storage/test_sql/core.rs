use crate::abi::consts::{SEC_SCHEMA, SIFT_CDLA_INDEXED_DIR};
use crate::abi::sift_types::CSiftCell;
use crate::f2::storage::abi::base::{CColIn, SEC_GRANULES, SEC_ZONES, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED};
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::granule::part::write_abi::{CPartIn, CSecInput};
use crate::f2::storage::l0::rowbuf::buf_granule::{RowBufGuard, sift_r3_rowbuf_add, sift_rowbuf_rows};
use crate::f2::storage::test_sql::common::{
    CPlanSnap, F2_NCOLS, arg_bound_rs, col_meta_read, encode_key, encode_row_key, find_gen_rs, find_parts_rs, gen_row,
    make_test_spec, make_tid, manifest_new_gen, open_idx_share_nolock, part_open_rs, part_read_sec_rs, part_section_rs,
    part_write_rows_rs, part_write_rs, xmin_of_rs,
};
use crate::f2::storage::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, LOCK_NO, REL_CLOSE_INDEX, REL_OPEN_STORE_TEST, RelGuard, SqlRet, TEST_ACCESS_EXCLUSIVE_LOCK,
    arg_bool, arg_i32, arg_i64, arg_oid, d_i32, d_i64, datum_i64_array, datum_record, pg_xact_ctx, srf_begin, srf_put,
};
use crate::f2::storage::test_sql::requests;
use crate::f2::storage::tier::build_anchor::sift_tier_release_extents;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;
const SEC_LEAF_STATS: u16 = SiftSectionTag::SecLeafStats as u16;
const F2T_AM_COL: i64 = 2;
const F2T_SCOPEREF_ACTIVE: u8 = 1;
use crate::f2::storage::abi::consts::{F2T_TIER_HOT_L0, F2T_TIER_WARM_L1, SIFT_META_FLAG_UNKEYED};
#[repr(C)]
#[derive(Copy, Clone)]
struct CF2ScanStats {
    exact: i64,
    recheck: i64,
    zone_skipped: i64,
    read: i64,
    sparse: i64,
    parts_read: i64,
    parts_time_skipped: i64,
    partitions_time_skipped: i64,
    skip_probed: i64,
    skip_pruned: i64,
    part_pruned: i64,
    compressed: i64,
    late_skipped: i64,
    prefetched: i64,
    strides_pruned: i64,
}
sift_pg_base::from_zeros!(CF2ScanStats);
#[repr(C)]
#[derive(Copy, Clone)]
struct CPlanCacheStats {
    hits: i64,
    refreshes: i64,
    builds: i64,
    private_builds: i64,
    partlists_read: i64,
    shm_loads: i64,
    shm_publishes: i64,
}
sift_pg_base::from_zeros!(CPlanCacheStats);
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeRef {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}
unsafe extern "C" {
    static mut sift_f2_scan_stats: CF2ScanStats;
    static mut sift_plan_cache_stats: CPlanCacheStats;
}
pub fn sql_scan_counters(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let cc = requests::CacheStats { reset, ..Default::default() }.run()?;
    let kernel = cc.count;
    let st = unsafe {
        let st = sift_f2_scan_stats;
        if reset {
            sift_f2_scan_stats = sift_pg_base::zero::FromZeros::new_zeroed();
        }
        st
    };
    let vals = [
        st.exact,
        st.recheck,
        st.zone_skipped,
        st.read,
        st.sparse,
        st.skip_probed,
        st.skip_pruned,
        st.part_pruned,
        st.compressed,
        st.late_skipped,
        kernel as i64,
        st.prefetched,
        st.strides_pruned,
    ];
    Ok(SqlRet::Datum(datum_i64_array(&vals)?))
}
macro_rules! sql_stat_array_reset {
    ($fcinfo:expr, $stat:ident, |$s:ident| $vals:expr) => {{
        let reset = arg_bool($fcinfo, 0)?;
        let vals = unsafe {
            let $s = $stat;
            if reset {
                $stat = sift_pg_base::zero::FromZeros::new_zeroed();
            }
            $vals
        };
        Ok(SqlRet::Datum(datum_i64_array(&vals)?))
    }};
}
pub fn sql_prune_counters(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    sql_stat_array_reset!(fcinfo, sift_f2_scan_stats, |st| [
        st.parts_read,
        st.parts_time_skipped,
        st.partitions_time_skipped
    ])
}
pub fn sql_plan_cache(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    sql_stat_array_reset!(fcinfo, sift_plan_cache_stats, |c| [
        c.hits,
        c.refreshes,
        c.builds,
        c.private_builds,
        c.partlists_read
    ])
}
pub fn sql_plan_cache_shm(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let vals = unsafe {
        let v = [sift_plan_cache_stats.shm_loads, sift_plan_cache_stats.shm_publishes];
        if reset {
            sift_plan_cache_stats.shm_loads = 0;
            sift_plan_cache_stats.shm_publishes = 0;
        }
        v
    };
    Ok(SqlRet::Datum(datum_i64_array(&vals)?))
}
pub fn sql_plan_cache_drop(_fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let c = requests::EvictPlans;
    c.call()?;
    Ok(SqlRet::Void)
}
pub fn sql_scan_owns_cddir(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let c = requests::ScanPlan { relation: rel.host().as_ptr().cast(), ..Default::default() }.run()?;
    let plan = unsafe { &*c.plan.cast::<CPlanSnap>() };
    let mut indexed = false;
    let mut complete = true;
    for tail in plan.tails() {
        if (tail.col_delta.flags & SIFT_CDLA_INDEXED_DIR) == 0 {
            continue;
        }
        indexed = true;
        complete &= !tail.cd_entries.is_null() && tail.ncd_entries == i32::from(tail.col_delta.npages);
    }
    Ok(SqlRet::bool(indexed && complete))
}
pub fn sql_plan_snapshot(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let cx = pg_xact_ctx(0)?.cur_cx;
    let c = requests::PlanCache { relation: rel.host().as_ptr().cast(), context: (cx).cast(), ..Default::default() }
        .run()?;
    let snap = unsafe { &*c.plan.cast::<CPlanSnap>() };
    let mut nparts = 0i64;
    for pi in 0..snap.npartitions() {
        let _ = snap.visit_parts(rel.host(), pi, |_| {
            nparts += 1;
            core::ops::ControlFlow::Continue::<()>(())
        })?;
    }
    let v = [
        d_i32(snap.npartitions() as i32),
        d_i64(nparts),
        d_i64(snap.total_rows as i64),
        d_i64(snap.manifest_version as i64),
    ];
    srf_put(rsi, &v, &[false; 4])?;
    Ok(SqlRet::Void)
}
pub fn sql_f2_init(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel =
        RelGuard::open(arg_oid(fcinfo, 0)?, TEST_ACCESS_EXCLUSIVE_LOCK, REL_OPEN_STORE_TEST, REL_CLOSE_INDEX, LOCK_NO)?;
    requests::InitMeta {
        relation: rel.host().as_ptr().cast(),
        kind: F2T_AM_COL,
        major: 0,
        minor: 0x5EED,
        flags: u64::from(SIFT_META_FLAG_UNKEYED),
    }
    .run()?;
    Ok(SqlRet::Void)
}
pub fn sql_meta_resize(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, TEST_ACCESS_EXCLUSIVE_LOCK, LOCK_NO)?;
    let new_sz = arg_i32(fcinfo, 1)? as u64;
    let pin = BufPin::read(rel.host(), 0, 0, BUF_LOCK_EXCL)?;
    let was = u16::from_ne_bytes(
        unsafe { sift_pg_base::guard::opt_slice(pin.data, 12) }[10..12].try_into().unwrap_or([0; 2]),
    );
    pin.finish(true, false, Some(new_sz), false)?;
    Ok(SqlRet::i32(i32::from(was)))
}
pub fn sql_f2_meta(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let m = col_meta_read(rel.host())?;
    let v = [
        d_i32(i32::from(m.common.format_major)),
        d_i32(i32::from(m.common.format_minor)),
        d_i32(m.common.struct_size as i32 - i32::from(m.inline_len)),
        d_i64(i64::from(m.high_water)),
        d_i64(i64::from(m.meta_slab_end)),
        d_i32(m.npartitions as i32),
        d_i64(m.manifest_version as i64),
        d_i64(m.next_gen as i64),
        d_i64(m.next_part_id as i64),
        d_i64(m.total_rows as i64),
        d_i64(m.total_dead as i64),
        d_i32(m.partdir_level as i32),
    ];
    Ok(SqlRet::Datum(datum_record(fcinfo, &v, &[false; 12])?))
}
pub fn sql_f2_scopes(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let first = arg_i32(fcinfo, 1)?;
    let n = arg_i32(fcinfo, 2)?;
    let lo = [0u8; SIFT_BOUND_BYTES];
    let refs: Vec<CScopeRef> = (0..n.max(0))
        .map(|i| CScopeRef {
            scope_ord: (first + i) as u16,
            flags: F2T_SCOPEREF_ACTIVE,
            pad: 0,
            header_blk: (1000 + first + i) as u32,
            meta_gen: (7 + first + i) as u64,
        })
        .collect();
    let ver = crate::f2::storage::test_sql::common::manifest_commit_rs(rel.host(), 1, &lo, &[], &[], 0, &[], &refs)?;
    Ok(SqlRet::i64(ver as i64))
}
pub(super) fn read_scope_refs(
    rel: &HostRel,
    meta: &sift_f2_manifest::wire::SiftColMetaPageData,
) -> Result<Vec<CScopeRef>, SiftError> {
    let c = requests::ReadScopes {
        relation: rel.as_ptr().cast(),
        meta: (&raw const *meta).cast::<u8>().cast_mut(),
        ..Default::default()
    }
    .run()?;
    let n = c.count as usize;
    if n == 0 || c.scopes.is_null() {
        return Ok(Vec::new());
    }
    let ptr: *const CScopeRef = c.scopes.cast();
    Ok(unsafe { sift_pg_base::guard::opt_slice(ptr, n) }.to_vec())
}
pub fn sql_f2_scope_dir(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let m = col_meta_read(rel.host())?;
    for r in read_scope_refs(rel.host(), &m)? {
        let v = [
            d_i32(i32::from(r.scope_ord)),
            d_i32(i32::from(r.flags)),
            d_i64(i64::from(r.header_blk)),
            d_i64(r.meta_gen as i64),
        ];
        srf_put(rsi, &v, &[false; 4])?;
    }
    Ok(SqlRet::Void)
}
pub fn sql_f2_sections(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let required_unknown = arg_bool(fcinfo, 1)?;
    let inline_cap = arg_i32(fcinfo, 2)?;
    let max_extent = arg_i32(fcinfo, 3)? as u32;
    let nbytes = arg_i64(fcinfo, 4)? as usize;
    let big: Vec<u8> = (0..nbytes).map(|i| (i.wrapping_mul(31).wrapping_add(7)) as u8).collect();
    let small: Vec<u8> = (0u8..100).collect();
    let odd = [0x5Au8; 50];
    let schema = [b'S'; 64];
    let stats = [b'T'; 40];
    let mk_in = |tag: u16, flags: u16, data: &[u8], inl: bool| CSecInput {
        tag,
        flags,
        _pad0: 0,
        data: data.as_ptr().cast(),
        len: data.len() as u64,
        inline_in_header: inl,
        _pad1: [0; 7],
        fill: None,
        fill_arg: ptr::null_mut(),
    };
    let mut secs = vec![
        mk_in(SEC_SCHEMA, SIFT_SEC_FLAG_REQUIRED, &schema, true),
        mk_in(SEC_LEAF_STATS, 0, &stats, true),
        mk_in(SEC_GRANULES, SIFT_SEC_FLAG_REQUIRED, &big, false),
        mk_in(SEC_ZONES, 0, &small, false),
        mk_in(0x02FF, 0, &odd, false),
    ];
    if required_unknown {
        secs.push(mk_in(0x0FFF, SIFT_SEC_FLAG_REQUIRED, &odd, false));
    }
    let pgen = manifest_new_gen(rel.host(), 1)?;
    let mut pin: CPartIn = sift_pg_base::zero::FromZeros::new_zeroed();
    pin.part_id = 1;
    pin.part_gen = pgen;
    pin.level = 1;
    pin.sections = secs.as_ptr();
    pin.nsections = secs.len() as c_int;
    pin.inline_extent_cap = inline_cap;
    pin.max_extent_blocks = max_extent;
    let d = part_write_rs(rel.host(), &pin)?;
    let p = part_open_rs(rel.host(), d.header_blk, pgen, 1)?;
    let (hdr, nextlist, secdir) = (*(*p).hdr(), (*p).nextlist_pages(), (*p).secdir());
    let (mut skipped, mut good) = (0i32, 0i32);
    for sd in secdir {
        let got = part_read_sec_rs(rel.host(), &p, sd.tag)?;
        let want: &[u8] = match sd.tag {
            t if t == SEC_GRANULES => &big,
            t if t == SEC_ZONES => &small,
            t if t == SEC_SCHEMA => &schema,
            t if t == SEC_LEAF_STATS => &stats,
            _ => &odd,
        };
        skipped += i32::from(SiftSectionTag::from_u16(sd.tag).is_none());
        if let Some(data) = got {
            good += i32::from(data.len() as u64 == sd.len && &*data == want);
        }
    }
    let sch_inl = part_section_rs(&p, SEC_SCHEMA).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    let st_inl = part_section_rs(&p, SEC_LEAF_STATS).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    let zn_inl = part_section_rs(&p, SEC_ZONES).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    SqlRet::text(&format!(
        "sections={} verified={good} unknown_skipped={skipped} extents={} inline={} indirect_pages={nextlist} inline_sections={} zones_inline={}",
        hdr.nsec,
        hdr.total_extents,
        hdr.ninline_extents,
        i32::from(sch_inl) + i32::from(st_inl),
        i32::from(zn_inl)
    ))
}

fn write_rows(
    rel: &HostRel,
    part_id: u32,
    n: i32,
    base: i64,
    tid_base: i64,
    xmin: u32,
    level: i32,
    mode: i32,
    preagg: bool,
    reverse: bool,
) -> Result<CSiftPartDesc, SiftError> {
    unsafe {
        let spec = make_test_spec(preagg);
        let mut rb = RowBufGuard::new(&spec, c"sift row buffer")?;
        for j in 0..n {
            let i = if reverse { n - 1 - j } else { j };
            let k = base + i64::from(i);
            let (mv, mn, dv, _dn, sv, sn) = gen_row(mode, k);
            let mut cells: [CSiftCell; F2_NCOLS] = sift_pg_base::zero::FromZeros::new_zeroed();
            cells[0].i = k;
            cells[1].isnull = sn;
            cells[1].s = sv.as_ptr().cast();
            cells[1].slen = sv.len() as u32;
            cells[2].isnull = mn;
            cells[2].i = mv;
            cells[3].i = dv;
            let tid = make_tid(tid_base, i);
            let key = encode_row_key(k, tid);
            sift_r3_rowbuf_add(&mut rb, tid, xmin, 0, 0, Some(&key), &cells, &[])?;
        }
        let _ = crate::f2::storage::l0::rowbuf_sort::sift_rowbuf_sort(
            core::ptr::from_mut(&mut *rb).cast(),
            (&raw const spec).cast(),
        );
        let mut cols: [CColIn; F2_NCOLS] = sift_pg_base::zero::FromZeros::new_zeroed();
        let rows = sift_rowbuf_rows(&*rb, &mut cols, &spec)?;
        let pgen = manifest_new_gen(rel, 1)?;
        let tier = if level == 0 { F2T_TIER_HOT_L0 } else { F2T_TIER_WARM_L1 };
        part_write_rows_rs(rel, part_id, pgen, level as u16, tier, &rows)
    }
}
pub fn sql_f2_add_part(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = arg_bound_rs(fcinfo, 2)?;
    let d = write_rows(
        rel.host(),
        part_id as u32,
        arg_i32(fcinfo, 3)?,
        arg_i64(fcinfo, 4)?,
        arg_i64(fcinfo, 5)?,
        xmin_of_rs(arg_i64(fcinfo, 6)?)?,
        arg_i32(fcinfo, 7)?,
        arg_i32(fcinfo, 8)?,
        arg_bool(fcinfo, 9)?,
        arg_bool(fcinfo, 10)?,
    )?;
    let _ = crate::f2::storage::test_sql::common::manifest_commit_rs(rel.host(), part_id, &lo, &[], &[d], 0, &[], &[])?;
    Ok(SqlRet::i64(d.part_gen as i64))
}
pub fn sql_f2_drop_part(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let (entry, parts) = find_parts_rs(rel.host(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let pgen = d.part_gen;
    let ver = unsafe {
        let release = sift_tier_release_extents(
            rel.host(),
            entry.part_id,
            sift_pg_base::guard::opt_slice(parts.as_ptr().cast(), parts.len()),
            &[pgen],
            true,
        )?;
        let ext = sift_pg_base::guard::opt_slice(release.ext.cast(), release.n as usize);
        crate::f2::storage::test_sql::common::manifest_commit_rs(
            rel.host(),
            entry.part_id,
            &entry.key_lo,
            &[pgen],
            &[],
            0,
            ext,
            &[],
        )?
    };
    Ok(SqlRet::i64(ver as i64))
}
fn split_manifest_part(rel: &HostRel, part_id: u64, lo: &[u8], hi: &[u8]) -> Result<u64, SiftError> {
    let mut c = requests::SplitManifest { relation: rel.as_ptr().cast(), ..Default::default() };
    c.part_id = part_id;
    c.low = lo.as_ptr() as *mut _;
    c.high = hi.as_ptr() as *mut _;
    c.call()?;
    Ok(c.part_id)
}
pub fn sql_f2_split(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let lo = arg_bound_rs(fcinfo, 2)?;
    let sp = encode_key(arg_i64(fcinfo, 3)?);
    Ok(SqlRet::i64(split_manifest_part(rel.host(), arg_i64(fcinfo, 1)? as u64, &lo, &sp)? as i64))
}
pub fn sql_f2_split_many(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let mut id = arg_i64(fcinfo, 1)? as u64;
    let mut lo = arg_bound_rs(fcinfo, 2)?;
    let n = arg_i32(fcinfo, 3)?;
    let step = arg_i64(fcinfo, 4)?;
    for i in 1..=n {
        let sp = encode_key(i64::from(i) * step);
        id = split_manifest_part(rel.host(), id, &lo, &sp)?;
        lo = sp;
    }
    Ok(SqlRet::i32(n))
}
pub fn sql_f2_merge(fcinfo: &sift_abi::HostCallInfo) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::write_index(fcinfo)?;
    let a = arg_bound_rs(fcinfo, 2)?;
    let b = arg_bound_rs(fcinfo, 4)?;
    let mut c = requests::MergeManifest { relation: rel.host().as_ptr().cast(), ..Default::default() };
    c.left_id = arg_i64(fcinfo, 1)? as u64;
    c.left_key = a.as_ptr() as *mut _;
    c.right_id = arg_i64(fcinfo, 3)? as u64;
    c.right_key = b.as_ptr() as *mut _;
    c.call()?;
    Ok(SqlRet::Void)
}
pub use super::core_leaves::*;
