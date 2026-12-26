//! SQL test harnesses for `core` (metapage init/resize/read, scan/prune/plan-cache counters,
//! scope directory, section tests, add/drop/split/merge parts, partitions/parts/range SRFs,
//! check/check_keys, leaves dump, pending_dead, and array layout check).

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;
use core::slice;

use sift_abi::SiftErrBuf;
use sift_abi::format::SIFT_BOUND_BYTES;
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CColIn, CExtent, SEC_GRANULES, SEC_ZONES, SIFT_SEC_FLAG_INLINE, SIFT_SEC_FLAG_REQUIRED, pg_free,
};
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::f2d_storage_ffi::build_tier_anchor_ffi::sift_rs_tier_release_extents;
use crate::f2d_storage_ffi::test_sql::common::{
    CPlanSnap, F2_NCOLS, arg_bound_rs, col_meta_read, encode_key, find_gen_rs, find_parts_rs,
    gen_row, make_test_spec, make_tid, manifest_new_gen, open_idx_share_nolock, part_open_rs,
    part_read_sec_rs, part_section_rs, part_write_rows_rs, part_write_rs, xmin_of_rs,
};
use crate::f2d_storage_ffi::test_sql::host::{
    BUF_LOCK_EXCL, BufPin, F2tCall, LOCK_ACCESS_EXCL, LOCK_NO, LOCK_ROW_EXCL, REL_CLOSE_INDEX,
    REL_OPEN_STORE_TEST, RelGuard, SqlRet, arg_bool, arg_i32, arg_i64, arg_oid, check_st, d_i32,
    d_i64, datum_i64_array, datum_record, host_call, pg_xact_ctx, srf_begin, srf_put,
};
use crate::r3_f2_gp_ffi::granule_part_ffi::write_abi::{CPartIn, CSecInput};
use crate::r3_f2_gp_ffi::rowbuf_ffi::CCell;
use crate::r3_f2_gp_ffi::rowbuf_ffi::api::sift_rowbuf_new;
use crate::r3_f2_gp_ffi::rowbuf_ffi::buf_granule::{sift_r3_rowbuf_add, sift_rowbuf_rows};

#[allow(unused_imports)]
use crate::abi::consts::SEC_SCHEMA;
const SEC_LEAF_STATS: u16 = SiftSectionTag::SecLeafStats as u16;
const F2T_AM_COL: i64 = 2;
const F2T_META_FLAG_UNKEYED: u64 = 1 << 0;
const F2T_SCOPEREF_ACTIVE: u8 = 1;
const F2T_CDLA_INDEXED_DIR: u16 = 1 << 0;
use crate::f2::storage::abi::consts::F2T_TIER_HOT_L0;
use crate::f2::storage::abi::consts::F2T_TIER_WARM_L1;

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

#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CScopeRef {
    pub scope_ord: u16,
    pub flags: u8,
    pub pad: u8,
    pub header_blk: u32,
    pub meta_gen: u64,
}

#[repr(C)]
struct CPlanTailCdView {
    _head: [u8; 48],
    cd_delta_head: u32,
    cd_npages: u32,
    cd_flags: u16,
    _mid: [u8; 102],
    cd_entries: *const c_void,
    ncd_entries: c_int,
    _tail: [u8; 32],
}

unsafe extern "C" {
    static mut sift_f2_scan_stats: CF2ScanStats;
    static mut sift_plan_cache_stats: CPlanCacheStats;
}

pub fn sql_scan_counters(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    let mut cc = F2tCall::default();
    cc.b[0] = reset;
    host_call(97, &mut cc)?;
    let kernel = cc.u[0];
    // SAFETY: backend-local non-TLS scan stats global.
    let st = unsafe {
        let st = sift_f2_scan_stats;
        if reset {
            sift_f2_scan_stats = zeroed();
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

pub fn sql_prune_counters(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    // SAFETY: backend-local scan stats.
    let vals = unsafe {
        let st = sift_f2_scan_stats;
        if reset {
            sift_f2_scan_stats = zeroed();
        }
        [
            st.parts_read,
            st.parts_time_skipped,
            st.partitions_time_skipped,
        ]
    };
    Ok(SqlRet::Datum(datum_i64_array(&vals)?))
}

pub fn sql_plan_cache(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    // SAFETY: backend-local plan cache stats.
    let vals = unsafe {
        let c = sift_plan_cache_stats;
        if reset {
            sift_plan_cache_stats = zeroed();
        }
        [
            c.hits,
            c.refreshes,
            c.builds,
            c.private_builds,
            c.partlists_read,
        ]
    };
    Ok(SqlRet::Datum(datum_i64_array(&vals)?))
}

pub fn sql_plan_cache_shm(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let reset = arg_bool(fcinfo, 0)?;
    // SAFETY: backend-local plan cache stats.
    let vals = unsafe {
        let v = [
            sift_plan_cache_stats.shm_loads,
            sift_plan_cache_stats.shm_publishes,
        ];
        if reset {
            sift_plan_cache_stats.shm_loads = 0;
            sift_plan_cache_stats.shm_publishes = 0;
        }
        v
    };
    Ok(SqlRet::Datum(datum_i64_array(&vals)?))
}

pub fn sql_plan_cache_drop(_fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let mut c = F2tCall::default();
    host_call(115, &mut c)?;
    Ok(SqlRet::Void)
}

pub fn sql_scan_owns_cddir(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    host_call(116, &mut c)?;
    // SAFETY: `sift_f2_scan_plan_get` returns a valid `SiftPlanSnapshot` with `tails`.
    let plan = unsafe { &*c.p[1].cast::<CPlanSnap>() };
    let mut indexed = false;
    let mut complete = true;
    for i in 0..plan.npartitions as usize {
        // SAFETY: `plan.tails` has `npartitions` entries.
        let tail = unsafe { &*plan.tails.cast::<CPlanTailCdView>().add(i) };
        if (tail.cd_flags & F2T_CDLA_INDEXED_DIR) == 0 {
            continue;
        }
        indexed = true;
        complete &= !tail.cd_entries.is_null() && tail.ncd_entries as u32 == tail.cd_npages;
    }
    Ok(SqlRet::bool(indexed && complete))
}

pub fn sql_plan_snapshot(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let cx = pg_xact_ctx(0)?.cur_cx;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.p[1] = cx;
    host_call(113, &mut c)?;
    // SAFETY: `sift_plan_cache_get` returns a valid `SiftPlanSnapshot`.
    let snap = unsafe { &*c.p[2].cast::<CPlanSnap>() };
    let mut nparts = 0i64;
    for i in 0..snap.npartitions as usize {
        // SAFETY: `snap.partlists` has `npartitions` entries.
        nparts += i64::from(unsafe { (*snap.partlists.add(i)).nparts });
    }
    let v = [
        d_i32(snap.npartitions),
        d_i64(nparts),
        d_i64(snap.total_rows as i64),
        d_i64(snap.manifest_version as i64),
    ];
    srf_put(rsi, &v, &[false; 4])?;
    Ok(SqlRet::Void)
}

pub fn sql_f2_init(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open(
        arg_oid(fcinfo, 0)?,
        LOCK_ACCESS_EXCL,
        REL_OPEN_STORE_TEST,
        REL_CLOSE_INDEX,
        LOCK_NO,
    )?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.i[0] = F2T_AM_COL;
    c.u[0] = 0;
    c.u[1] = 0x5EED;
    c.u[2] = F2T_META_FLAG_UNKEYED;
    host_call(41, &mut c)?;
    Ok(SqlRet::Void)
}

pub fn sql_meta_resize(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_raw(fcinfo, LOCK_ACCESS_EXCL, LOCK_NO)?;
    let new_sz = arg_i32(fcinfo, 1)? as u64;
    let pin = BufPin::read(rel.raw(), 0, 0, BUF_LOCK_EXCL)?;
    // SAFETY: `SiftColMetaPageData.common.struct_size` is at offset 10 of page data.
    let was = unsafe { ptr::read_unaligned(pin.data.add(10).cast::<u16>()) };
    pin.finish(true, false, Some(new_sz), false)?;
    Ok(SqlRet::i32(i32::from(was)))
}

pub fn sql_f2_meta(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let m = col_meta_read(rel.raw())?;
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

pub fn sql_f2_scopes(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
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
    let ver = crate::f2d_storage_ffi::test_sql::common::manifest_commit_rs(
        rel.raw(),
        1,
        lo.as_ptr(),
        ptr::null(),
        0,
        ptr::null(),
        0,
        0,
        ptr::null(),
        0,
        refs.as_ptr().cast(),
        n,
    )?;
    Ok(SqlRet::i64(ver as i64))
}

pub fn sql_f2_scope_dir(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = open_idx_share_nolock(fcinfo)?;
    let rsi = srf_begin(fcinfo)?;
    let m = col_meta_read(rel.raw())?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.p[1] = (&raw const m).cast_mut().cast();
    host_call(49, &mut c)?;
    let n = c.u[0] as usize;
    if n > 0 && !c.p[2].is_null() {
        // SAFETY: `sift_manifest_read_scopes` returned `n` valid `CScopeRef`s.
        let refs = unsafe { slice::from_raw_parts(c.p[2].cast::<CScopeRef>(), n) };
        for r in refs {
            let v = [
                d_i32(i32::from(r.scope_ord)),
                d_i32(i32::from(r.flags)),
                d_i64(i64::from(r.header_blk)),
                d_i64(r.meta_gen as i64),
            ];
            srf_put(rsi, &v, &[false; 4])?;
        }
    }
    Ok(SqlRet::Void)
}

pub fn sql_f2_sections(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let required_unknown = arg_bool(fcinfo, 1)?;
    let inline_cap = arg_i32(fcinfo, 2)?;
    let max_extent = arg_i32(fcinfo, 3)? as u32;
    let nbytes = arg_i64(fcinfo, 4)? as usize;

    let big: Vec<u8> = (0..nbytes)
        .map(|i| (i.wrapping_mul(31).wrapping_add(7)) as u8)
        .collect();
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
    let pgen = manifest_new_gen(rel.raw(), 1)?;
    // SAFETY: `CPartIn` is POD.
    let mut pin: CPartIn = unsafe { zeroed() };
    pin.part_id = 1;
    pin.part_gen = pgen;
    pin.level = 1;
    pin.sections = secs.as_ptr();
    pin.nsections = secs.len() as c_int;
    pin.inline_extent_cap = inline_cap;
    pin.max_extent_blocks = max_extent;
    let d = part_write_rs(rel.raw(), &pin)?;
    let p = part_open_rs(rel.raw(), d.header_blk, pgen, 1)?;
    // SAFETY: `p` is a valid opened `CSiftPart`.
    let (hdr, nextlist, secdir) = unsafe {
        (
            (*p).hdr,
            (*p).nextlist_pages,
            slice::from_raw_parts((*p).secdir, (*p).hdr.nsec as usize),
        )
    };
    let mut skipped = 0i32;
    let mut good = 0i32;
    for sd in secdir {
        let got = part_read_sec_rs(rel.raw(), p, sd.tag)?;
        let want: &[u8] = match sd.tag {
            t if t == SEC_GRANULES => &big,
            t if t == SEC_ZONES => &small,
            t if t == SEC_SCHEMA => &schema,
            t if t == SEC_LEAF_STATS => &stats,
            _ => &odd,
        };
        skipped += i32::from(SiftSectionTag::from_u16(sd.tag).is_none());
        if let Some((ptr, len)) = got {
            // SAFETY: `ptr` has `len` valid bytes.
            let eq = len == sd.len
                && len as usize == want.len()
                && unsafe { slice::from_raw_parts(ptr, len as usize) == want };
            good += i32::from(eq);
            // SAFETY: free section bytes.
            unsafe { pg_free(ptr.cast()) };
        }
    }
    let sch_inl =
        part_section_rs(p, SEC_SCHEMA).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    let st_inl =
        part_section_rs(p, SEC_LEAF_STATS).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    let zn_inl =
        part_section_rs(p, SEC_ZONES).is_some_and(|s| (s.flags & SIFT_SEC_FLAG_INLINE) != 0);
    SqlRet::text(&format!(
        "sections={} verified={good} unknown_skipped={skipped} extents={} inline={} indirect_pages={nextlist} inline_sections={} zones_inline={}",
        hdr.nsec,
        hdr.total_extents,
        hdr.ninline_extents,
        i32::from(sch_inl) + i32::from(st_inl),
        i32::from(zn_inl)
    ))
}

#[allow(clippy::too_many_arguments)]
fn write_rows(
    rel: *mut c_void,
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
    let spec = make_test_spec(preagg);
    // SAFETY: `sift_rowbuf_new` allocates a `CRowBuf`.
    let rb = unsafe { sift_rowbuf_new((&raw const spec).cast()) };
    let mut eb = SiftErrBuf::zeroed();
    for j in 0..n {
        let i = if reverse { n - 1 - j } else { j };
        let k = base + i64::from(i);
        let (mv, mn, dv, _dn, sv, sn) = gen_row(mode, k);
        // SAFETY: `CCell` is POD.
        let mut cells: [CCell; F2_NCOLS] = unsafe { zeroed() };
        cells[0].i = k;
        cells[1].isnull = sn;
        cells[1].s = sv.as_ptr().cast();
        cells[1].slen = sv.len() as u32;
        cells[2].isnull = mn;
        cells[2].i = mv;
        cells[3].i = dv;
        let key = encode_key(k);
        // SAFETY: `sift_r3_rowbuf_add` returns `SiftStatus`.
        check_st(
            unsafe {
                sift_r3_rowbuf_add(
                    rb,
                    make_tid(tid_base, i),
                    xmin,
                    0,
                    0,
                    key.as_ptr(),
                    cells.as_ptr(),
                    ptr::null(),
                    &mut eb,
                )
            },
            &eb,
        )?;
    }
    // SAFETY: `sift_rowbuf_sort` is pure Rust.
    unsafe {
        let _ = crate::f2_part_l0_ffi::rowbuf_sort::sift_rowbuf_sort(
            rb.cast(),
            (&raw const spec).cast(),
        );
    }
    // SAFETY: `CColIn` is POD; `sift_rowbuf_rows` builds `CRows` view.
    let mut cols: [CColIn; F2_NCOLS] = unsafe { zeroed() };
    let rows = unsafe { sift_rowbuf_rows(rb, cols.as_mut_ptr(), (&raw const spec).cast()) };
    let pgen = manifest_new_gen(rel, 1)?;
    let tier = if level == 0 {
        F2T_TIER_HOT_L0
    } else {
        F2T_TIER_WARM_L1
    };
    part_write_rows_rs(
        rel,
        part_id,
        pgen,
        level as u16,
        tier,
        (&raw const rows).cast(),
    )
}

pub fn sql_f2_add_part(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let part_id = arg_i64(fcinfo, 1)? as u64;
    let lo = arg_bound_rs(fcinfo, 2)?;
    let d = write_rows(
        rel.raw(),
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
    let _ = crate::f2d_storage_ffi::test_sql::common::manifest_commit_rs(
        rel.raw(),
        part_id,
        lo.as_ptr(),
        ptr::null(),
        0,
        &d,
        1,
        0,
        ptr::null(),
        0,
        ptr::null(),
        0,
    )?;
    Ok(SqlRet::i64(d.part_gen as i64))
}

pub fn sql_f2_drop_part(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let (entry, parts) = find_parts_rs(rel.raw(), fcinfo, 1, 2)?;
    let d = find_gen_rs(&parts, arg_i64(fcinfo, 3)? as u64)?;
    let pgen = d.part_gen;
    let mut ext: *mut CExtent = ptr::null_mut();
    let mut nrel: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_rs_tier_release_extents` returns `SiftStatus`.
    check_st(
        unsafe {
            sift_rs_tier_release_extents(
                rel.raw(),
                entry.part_id,
                parts.as_ptr().cast::<c_void>(),
                parts.len() as c_int,
                &pgen,
                1,
                true,
                &mut ext,
                &mut nrel,
                &mut eb,
            )
        },
        &eb,
    )?;
    let ver = crate::f2d_storage_ffi::test_sql::common::manifest_commit_rs(
        rel.raw(),
        entry.part_id,
        entry.key_lo.as_ptr(),
        &pgen,
        1,
        ptr::null(),
        0,
        0,
        ext,
        nrel,
        ptr::null(),
        0,
    )?;
    Ok(SqlRet::i64(ver as i64))
}

pub fn sql_f2_split(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let lo = arg_bound_rs(fcinfo, 2)?;
    let sp = encode_key(arg_i64(fcinfo, 3)?);
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.u[0] = arg_i64(fcinfo, 1)? as u64;
    c.p[1] = lo.as_ptr().cast_mut().cast();
    c.p[2] = sp.as_ptr().cast_mut().cast();
    host_call(47, &mut c)?;
    Ok(SqlRet::i64(c.u[0] as i64))
}

pub fn sql_f2_split_many(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let mut id = arg_i64(fcinfo, 1)? as u64;
    let mut lo = arg_bound_rs(fcinfo, 2)?;
    let n = arg_i32(fcinfo, 3)?;
    let step = arg_i64(fcinfo, 4)?;
    for i in 1..=n {
        let sp = encode_key(i64::from(i) * step);
        let mut c = F2tCall::default();
        c.p[0] = rel.raw();
        c.u[0] = id;
        c.p[1] = lo.as_ptr().cast_mut().cast();
        c.p[2] = sp.as_ptr().cast_mut().cast();
        host_call(47, &mut c)?;
        id = c.u[0];
        lo = sp;
    }
    Ok(SqlRet::i32(n))
}

pub fn sql_f2_merge(fcinfo: *mut c_void) -> Result<SqlRet, SiftError> {
    let rel = RelGuard::open_index(fcinfo, LOCK_ROW_EXCL, LOCK_NO)?;
    let a = arg_bound_rs(fcinfo, 2)?;
    let b = arg_bound_rs(fcinfo, 4)?;
    let mut c = F2tCall::default();
    c.p[0] = rel.raw();
    c.u[0] = arg_i64(fcinfo, 1)? as u64;
    c.p[1] = a.as_ptr().cast_mut().cast();
    c.u[1] = arg_i64(fcinfo, 3)? as u64;
    c.p[2] = b.as_ptr().cast_mut().cast();
    host_call(48, &mut c)?;
    Ok(SqlRet::Void)
}

pub use super::core_leaves::*;
