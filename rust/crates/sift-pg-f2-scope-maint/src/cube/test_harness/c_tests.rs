use crate::cube::abi::*;
use crate::cube::cube::{ops::sift_rs_f2a_scube_add_rows, sift_rs_f2a_scube_init, sift_scube_free, sub_month::*};
use crate::cube::dayblock::*;
use crate::cube::ent_month_read::{EmMerge, em_merge_sections, em_read_header};
use crate::cube::object::{gidx::*, node_at, root_at};
use crate::cube::out::ScopeOut;
use crate::cube::route_api::{object::sift_scope_l2_find, rs_out, rs_void};
use crate::cube::views::PartMap;
use core::ffi::c_void;
use core::ptr;
use sift_abi::handles::SiftScopeMergeJob;
use sift_host::SiftError;
use sift_pg_base::pg::{PgBytes, xact};
use sift_pg_base::zero::FromZeros;

const MAX_WALK: u32 = 64;

extern "C" fn sift_scpool_close(p: Option<&mut SiftScopePoolC>) {
    if let Some(pool) = p {
        crate::cube::pool::sort::sift_scpool_close(pool);
    }
}

/// What `test/common/cube.h` calls, by position.
#[unsafe(no_mangle)]
pub static sift_vtbl_cube_c_tests: sift_pg_base::FnTable<14> = sift_pg_base::FnTable([
    sift_test_scope_walk as *const (),
    sift_test_dayblocks_read as *const (),
    sift_test_entity_months_merge as *const (),
    sift_test_cube_read as *const (),
    sift_test_seed as *const (),
    sift_test_months as *const (),
    sift_test_cube as *const (),
    sift_test_pool_init as *const (),
    sift_scpool_close as *const (),
    sift_test_mpost_build as *const (),
    sift_test_mpost_check as *const (),
    sift_mpost_lookup_parts as *const (),
    sift_mpost_merge_sources as *const (),
    sift_mpost_refresh_merge as *const (),
]);

/// # Safety
/// `bytes` must be readable for `len` bytes during `'a`.
unsafe fn buffer<'a>(bytes: *const u8, len: u32) -> &'a [u8] {
    // SAFETY: as above.
    unsafe { sift_pg_base::guard::opt_slice(bytes, len as usize) }
}

fn read_cube(read: impl FnOnce(&mut SiftScopeCubeAccC, &mut bool) -> Result<(), SiftError>) -> Result<(), SiftError> {
    let (mut acc, mut ok) = (SiftScopeCubeAccC::default(), false);
    read(&mut acc, &mut ok)?;
    if ok {
        unsafe { sift_scube_free(&mut acc) };
    }
    Ok(())
}

fn granule_refs(count: impl Fn(*mut SiftScopeGranRefC, *mut u32) -> Result<(), SiftError>) -> Result<(), SiftError> {
    let mut n = 0;
    count(ptr::null_mut(), &mut n)?;
    if n <= 1 << 16 {
        let mut refs = vec![SiftScopeGranRefC::default(); n as usize];
        count(refs.as_mut_ptr(), &mut n)?;
    }
    Ok(())
}

fn walk(m: &SiftScopeMetaC) -> Result<(), SiftError> {
    unsafe {
        for i in 0..m.hdr.nkeys.min(MAX_WALK) {
            let root = root_at(m, i)?;
            read_cube(|acc, ok| sift_rs_f2a_scope_key_cube(m, &root, SIFT_SCOPE_NO_MONTH, acc, &mut *ok))?;
            granule_refs(|refs, n| sift_rs_f2a_scope_key_refs(m, &root, refs, &mut *n))?;
            sift_scope_l2_find(m, root.scope_key, &mut SiftScopeL2RootC::default());
        }
        for i in 0..m.hdr.nl1_nodes.min(MAX_WALK) {
            let node = node_at(m, i)?;
            read_cube(|acc, ok| {
                sift_rs_f2a_scope_node_cube_needs_stored(m, &node, SIFT_SCOPE_NO_MONTH, true, true, acc, &mut *ok)
            })?;
            let mut refs = vec![SiftScopeGranRefC::default(); node.nrefs.max(1) as usize];
            sift_rs_f2a_scope_node_refs(m, &node, refs.as_mut_ptr(), &mut 0)?;
        }
        for granule in 0..m.hdr.total_granules.min(u64::from(MAX_WALK)) as u32 {
            sift_rs_f2a_scope_gidx_part(m, granule, &mut 0, &mut 0, &mut false)?;
        }
        if m.entity_month.is_empty() {
            return Ok(());
        }
        for entity in -1..4 {
            let shape = SiftScopeShapeC::default();
            read_cube(|acc, ok| {
                crate::cube::ent_month_read::sift_rs_f2a_scope_entity_month_cube(
                    m,
                    entity,
                    i32::MIN + 1,
                    i32::MAX,
                    true,
                    true,
                    shape,
                    acc,
                    &mut *ok,
                )
            })?;
        }
        Ok(())
    }
}

unsafe extern "C" fn sift_test_scope_walk(bytes: *const u8, len: u32) {
    unsafe {
        rs_void(|| {
            let mut meta: SiftScopeMetaC = FromZeros::new_zeroed();
            let object = Section::from(buffer(bytes, len));
            if crate::cube::object::meta::sift_rs_f2a_scope_meta_open_range(&mut meta, object, 0)? {
                walk(&meta)?;
                crate::cube::route_api::object::sift_scope_meta_close(&mut meta);
            }
            Ok(())
        });
    }
}

unsafe extern "C" fn sift_test_dayblocks_read(kind: u32, bytes: *const u8, len: u32) {
    let (mut days, mut months) = (SiftScopeDayTableC::default(), SiftScopeMonthTableC::default());
    let (mut all, mut ok, p) = (SiftScopeCubeAccC::default(), false, unsafe { buffer(bytes, len) });
    unsafe {
        rs_void(|| match kind {
            0 => crate::cube::dayblock::unpack::sift_rs_f2a_l1_days_read_range(
                p,
                i32::MIN,
                i32::MAX,
                crate::f2::cube::extrema::mm_all(),
                &mut days,
                &mut ok,
            ),
            1 => sift_rs_f2a_l1_excl_read(p, &mut all, &mut months, &mut days, &mut ok),
            _ => {
                let data = buffer(bytes, len);
                let input = Section::from(data);
                let entry_len = size_of::<SiftScopeDayBlockEntryC>() as u64;
                if input.len() < entry_len {
                    return Ok(());
                }
                let mut entry: SiftScopeDayBlockEntryC = input.read(0)?;
                entry.len = (input.len() - entry_len) as u32;
                if (entry.flags & SIFT_DAYBLOCK_LZ4) == 0 {
                    entry.raw_len = entry.len;
                }
                sift_rs_f2a_dayblock_unpack_to_table(&data[entry_len as usize..], &entry, &mut days).map(|_| ())
            }
        });
        sift_sday_free(&mut days);
        sift_smonth_free(&mut months);
    }
}

unsafe extern "C" fn sift_test_entity_months_merge(bytes: *const u8, len: u32) {
    unsafe {
        let section = Section::from(buffer(bytes, len));
        rs_void(|| {
            if em_read_header(section)?.is_none_or(|hdr| hdr.nentries == 0) {
                return Ok(());
            }
            let mut out = Vec::new();
            em_merge_sections(&[section], &EmMerge::default(), &mut out)
        });
    }
}

unsafe extern "C" fn sift_test_cube_read(bytes: *const u8, len: u32) {
    unsafe {
        rs_void(|| {
            read_cube(|acc, ok| {
                crate::cube::cubewire::sift_rs_f2a_scube_read_bytes(buffer(bytes, len), acc, true, true, &mut *ok)
            })
        });
    }
}

fn seed_cube(row_count: u64, time_min: i64, time_max: i64) -> SiftScopeCubeAccC {
    SiftScopeCubeAccC { row_count, time_min, time_max, has_time: true, ..SiftScopeCubeAccC::default() }
}

fn seed_dayblocks(kind: u32, out: &mut dyn ScopeOut) -> Result<(), SiftError> {
    let cube = seed_cube(5, 864_000, 864_000 + 3600);
    let (mut days, mut months) = (SiftScopeDayTableC::default(), SiftScopeMonthTableC::default());
    let month = 300;
    let first_day = sift_scope_day_of(sift_scope_month_start(month));
    {
        for day in 0..6 {
            unsafe { sift_rs_f2a_sday_merge_cube(&mut days, cube.shape, first_day + day * 3, &cube) }?;
        }
        sift_rs_f2a_smonth_merge_cube(&mut months, cube.shape, month, &cube)?;
        match kind {
            0 => sift_rs_f2a_l1_days_write(&mut days, out),
            1 => sift_rs_f2a_l1_excl_write(&cube, &mut months, &mut days, out),
            _ => {
                let (mut block, mut entry) = (Vec::new(), SiftScopeDayBlockEntryC::default());
                sift_sday_sort(&mut days);
                sift_rs_f2a_dayblock_pack_month(0, month, &days, 0, days.n, &mut block, 0, &mut entry)?;
                out.put(&entry)?;
                out.append(&block)
            }
        }
    }
}

fn seed_entity_months(out: &mut dyn ScopeOut) -> Result<(), SiftError> {
    use crate::cube::ent_month::{finish::*, run_writer::sift_rs_f2a_em_begin};
    let cube = seed_cube(3, 0, 3600);
    let wrote = unsafe {
        let cx = xact::current_context();
        let mut months = sift_rs_f2a_em_begin(sift_pg_base::pg::context(cx), cube.shape, None, 1 << 20, 0)?;
        for entity in 0..40i32 {
            let (month, excluded) = (590 + entity % 5, (entity % 2) as u8);
            sift_rs_f2a_em_add_cube(Some(months.as_mut()), i64::from(entity) * 7 - 20, month, excluded, &cube)?;
        }
        sift_rs_f2a_em_finish(months.as_mut(), out)?
    };
    if wrote { Ok(()) } else { Err(SiftError::invariant("no entity months were written")) }
}

/// Kinds 0 to 2 are those of `sift_test_dayblocks_read`, 3 is an entity-month section and 4 a cube.
unsafe extern "C" fn sift_test_seed(kind: u32, out: Option<&mut StringInfoDataC>) {
    let Some(out) = out else {
        return;
    };
    unsafe {
        let out: &mut dyn ScopeOut = PgBytes::from_mut(ptr::from_mut(out).cast());
        rs_void(|| match kind {
            0..=2 => seed_dayblocks(kind, out),
            3 => seed_entity_months(out),
            _ => crate::cube::cubewire::sift_rs_f2a_scube_write(out, &seed_cube(12, -3, 1 << 20)),
        });
    }
}

fn one_measure() -> SiftScopeShapeC {
    SiftScopeShapeC { nmeas: 1, ndims: 1, ..SiftScopeShapeC::default() }
}

extern "C" fn sift_test_months(n: i32) -> bool {
    let mut months = SiftScopeMonthTableC::default();
    unsafe {
        rs_void(|| (0..n).try_for_each(|i| sift_rs_f2a_smonth_get(&mut months, i, one_measure()).map(|_| ())));
        let found = (0..n).all(|i| sift_smonth_find(&months, i).is_some());
        sift_smonth_free(&mut months);
        found
    }
}

unsafe extern "C" fn sift_test_cube(n: u32, keys: *const i64, values: *const i64) -> bool {
    let (mut cube, mut rows): (_, SiftScopeRowsC) = (SiftScopeCubeAccC::default(), FromZeros::new_zeroed());
    rows.n = n;
    rows.dim[0] = keys;
    rows.meas[0] = values;
    unsafe {
        rs_void(|| {
            sift_rs_f2a_scube_init(&mut cube, one_measure())?;
            sift_rs_f2a_scube_add_rows(&mut cube, &rows, 0..n, &[])
        });
        let found = !sift_scube_group(&cube, 0, i64::from(n) - 1).is_null();
        sift_scube_free(&mut cube);
        found
    }
}

unsafe extern "C" fn sift_test_pool_init(pool: Option<&mut SiftScopePoolC>, limit: u64) {
    if let Some(pool) = pool {
        unsafe {
            rs_void(|| {
                crate::cube::pool::sift_scpool_init(pool, sift_pg_base::pg::context(xact::current_context()), limit)
            })
        };
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct MemberNote {
    part_id: u64,
    member: i64,
    granule: u32,
}

unsafe extern "C" fn sift_test_mpost_build(
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    notes: *const MemberNote,
    nnotes: u32,
    use_v2: bool,
    pool: *mut SiftScopePoolC,
    section: *mut SiftScopeSectionC,
) {
    use crate::cube::mpost::{serialize::sift_rs_f2a_mpost_finish_ver, *};
    let mut acc: SiftMpostAccC = FromZeros::new_zeroed();
    let mut budget =
        crate::cube::common::new_pool_budget(16 << 20, unsafe { sift_pg_base::pg::context(ptr::null_mut()) });
    unsafe {
        rs_void(|| {
            sift_rs_f2a_mpost_init(
                &mut acc,
                sift_pg_base::pg::context(xact::current_context()),
                core::ptr::NonNull::from(&mut budget),
            )?;
            for note in sift_pg_base::guard::opt_slice(notes, nnotes as usize) {
                sift_rs_f2a_mpost_note(&mut acc, note.part_id, note.member, note.granule)?;
            }
            (*section).set(sift_rs_f2a_mpost_finish_ver(
                &mut acc,
                PartMap::from_raw(parts, part_ids, nparts),
                use_v2,
                &mut *pool,
            )?);
            sift_rs_f2a_mpost_close(&mut acc)
        });
    }
}

extern "C" fn sift_test_mpost_check(section: &SiftScopeSectionC) -> bool {
    unsafe {
        rs_out(false, |ok| {
            *ok = crate::cube::mpost_read::sift_rs_f2a_mpost_check(section.get())?;
            Ok(())
        })
    }
}

unsafe extern "C" fn sift_mpost_lookup_parts(
    old: *const SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    sorted_members: *const i64,
    nmembers: u32,
    covered: *mut bool,
    cb: *const c_void,
    cb_arg: *mut c_void,
) -> bool {
    unsafe {
        rs_out(false, |o| {
            crate::f2::cube::mpost_read::lookup::sift_rs_f2a_mpost_lookup_parts(
                &*old,
                PartMap::from_raw(parts, part_ids, nparts),
                sift_pg_base::guard::opt_slice(sorted_members, nmembers as usize),
                (!covered.is_null()).then(|| sift_pg_base::guard::opt_slice_mut(covered, nparts as usize)),
                |member, gidx| {
                    let f: unsafe extern "C" fn(*mut c_void, i64, u32) = crate::cast_fn_ptr(cb);
                    sift_pg_base::pg::pg_try_call(|| f(cb_arg, member, gidx))
                },
                &mut *o,
            )
        })
    }
}
unsafe extern "C" fn sift_mpost_merge_sources(
    job: Option<&SiftScopeMergeJob>,
    out_pool: Option<&mut crate::cube::abi::SiftScopePoolC>,
    out_sec: Option<&mut SiftScopeSectionC>,
) -> bool {
    let (Some(job), Some(out_pool), Some(out_sec)) = (job, out_pool, out_sec) else {
        return false;
    };
    unsafe {
        rs_out(false, |o| {
            crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_merge_sources(
                &*ptr::from_ref(job).cast(),
                out_pool,
                out_sec,
                o,
            )
        })
    }
}
unsafe extern "C" fn sift_mpost_refresh_merge(
    old: Option<&SiftScopeMetaC>,
    fresh: Option<&SiftScopeMetaC>,
    job: Option<&crate::cube::abi::RustRefreshJob<'_>>,
    out_pool: Option<&mut crate::cube::abi::SiftScopePoolC>,
    out_sec: Option<&mut SiftScopeSectionC>,
) -> bool {
    let (Some(old), Some(fresh), Some(job), Some(out_pool), Some(out_sec)) = (old, fresh, job, out_pool, out_sec)
    else {
        return false;
    };
    unsafe {
        rs_out(false, |o| {
            crate::f2::cube::mpost_read::merge::sift_rs_f2a_mpost_refresh_merge(old, fresh, job, out_pool, out_sec, o)
        })
    }
}
