use core::ffi::c_void;
use sift_abi::{HostMemCtx, HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_try_status_fns;
#[derive(Default)]
#[repr(C)]
pub(super) struct PreparedScan {
    pub(super) irel: *mut sift_abi::HostRel,
    pub(super) snap: *mut HostSnap,
    pub(super) scan_s: *mut c_void,
    pub(super) f: *mut c_void,
    pub(super) router: *mut c_void,
    pub(super) keys: *mut c_void,
    pub(super) time: *mut c_void,
    pub(super) possible: bool,
    pub(super) union_keys: bool,
    pub(super) survey: bool,
    pub(super) recovery: bool,
    pub(super) npreds: i32,
    pub(super) heard_xmin: u64,
}
sift_pg_base::pg_status! {
    pub(super) fn f2e_parallel_prepare(scan: *mut sift_abi::HostIndexScan, prepared: *mut PreparedScan);
    pub(super) fn f2e_parallel_units(
        rel: *mut HostRel,
        scan: *mut sift_abi::HostIndexScan,
        snapshot: *mut HostSnap,
        staged: *const u64,
        n: i32,
        collect: unsafe extern "C" fn(
            *mut c_void,
            *mut c_void,
            *const crate::f2::storage::build::scan::types::CF2Unit,
            *mut c_void,
        ),
        arg: *mut c_void,
        magic: u64,
        shared: *mut *mut c_void,
    );
    pub(super) fn f2e_parallel_spans(rel: *mut HostRel, scan: *mut sift_abi::HostIndexScan, metadata: *mut c_void, desc: *mut sift_abi::PgTupleDesc, part_id: u32, count: *mut i32, items: *mut *mut u32);
}
pub(super) fn f2e_stream_note(tail: *mut sift_abi::handles::SiftPartTailView, matched: bool) {
    #[cfg(feature = "testing")]
    {
        static VISIT_ID: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let id = *VISIT_ID.get_or_init(|| {
            let (phases, resources) = (sift_pg_base::pg::bounds::phases(), sift_pg_base::pg::bounds::resources());
            for (i, res) in resources.iter().enumerate() {
                let Some(rid) = res.id.get().map(core::ffi::CStr::to_bytes) else { continue };
                let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(core::ffi::CStr::to_bytes)
                else {
                    continue;
                };
                if p == b"col.scan.schedule" && rid == b"stream_partition.visits" {
                    return i;
                }
            }
            usize::MAX
        });
        if id < 4096 {
            unsafe {
                sift_pg_base::pg::bounds::sift_backend_visits[id] =
                    sift_pg_base::pg::bounds::sift_backend_visits[id].wrapping_add(1);
            }
        }
        if matched {
            unsafe { crate::manifest::mf::io::sift_f2_note_plan_tail_hydration(tail.cast()) };
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = (tail, matched);
}
pg_try_status_fns! {
    pub(super) f2e_parallel_wanted(
        rel: *mut HostRel,
        scan: *mut sift_abi::HostIndexScan,
        entry: *mut c_void,
        tail: *mut c_void,
        desc: *mut sift_abi::PgTupleDesc,
        wanted: *mut bool,
    ) => {
        *wanted = if !desc.is_null() {
            crate::storage::build::scan::sift_f2_part_wanted(scan.cast(), tail.cast(), desc.cast())
        } else {
            crate::storage::build::scan::sparse_run::sift_f2_slab_wanted(rel, scan.cast(), entry.cast(), tail.cast())
        };
    };
    pub(super) f2e_stream_delta(rel: *mut HostRel, tail: *mut c_void, part_id: u32, version: u64, data: *mut *mut core::ffi::c_char, length: *mut u32) => {
        let mut tv: sift_pg_table::types::CSiftPartTailView = core::ptr::read(tail.cast());
        let mut dr = crate::host::CSiftColDeltaDiskReader {
            rel,
            part_id,
            snap_manifest_ver: version,
            head_mask: core::ptr::null_mut(),
        };
        let rdr = crate::host::sift_col_delta_disk_reader(&mut dr);
        let mut dblks: *mut u32 = core::ptr::null_mut();
        let mut ndir: core::ffi::c_int = 0;
        let mut cd_entries: *mut sift_pg_table::cd::dir_cov_pg::CSiftColDeltaDirEntry = core::ptr::null_mut();
        let mut cd_cov: *mut sift_table_f2::col_delta::dir_cov::CdCoverage = core::ptr::null_mut();
        let err_msg = sift_pg_table::cd::api::sift_cddir_chain_entries_cov(
            Some(&tv.col_delta),
            Some(&rdr),
            Some(&mut cd_entries),
            Some(&mut cd_cov),
            Some(&mut tv.ncd_cov),
            Some(&mut tv.cd_cov_complete),
            Some(&mut dblks),
            Some(&mut ndir),
        );
        tv.cd_entries = cd_entries.cast();
        tv.cd_cov = cd_cov.cast();
        if err_msg.is_null() && !tv.cd_entries.is_null() {
            let mut cb = sift_pg_sys::pg::StringInfoData {
                data: core::ptr::null_mut(),
                len: 0,
                maxlen: 0,
                cursor: 0,
            };
            tv.ncd_entries = i32::from(tv.col_delta.npages);
            sift_pg_base::pg::externs::initStringInfo(&mut cb);
            let mut off = 0u32;
            sift_pg_base::pg::frame::pg_rs_call(rel, |eb| {
                sift_pg_table::cd::api::sift_rs_cdview_append((&raw mut cb).cast(), (&raw const tv).cast(), &mut off, eb)
            });
            if cb.len > 0 {
                *data = cb.data;
                *length = cb.len as u32;
            } else {
                crate::c::sift_host_free(cb.data);
            }
        }
        if !dblks.is_null() {
            crate::c::sift_host_free(dblks);
        }
        if !tv.cd_entries.is_null() {
            crate::c::sift_host_free(tv.cd_entries);
        }
        if !tv.cd_cov.is_null() {
            crate::c::sift_host_free(tv.cd_cov);
        }
    };
    pub(super) f2e_stream_begin(caller: *mut HostMemCtx, stream: *mut *mut HostMemCtx, part: *mut *mut sift_abi::HostMemCtx, recovery: *mut bool) => {
        let s = sift_pg_sys::pg::AllocSetContextCreateInternal(caller.cast(), c"sift plan stream".as_ptr(), 0, 1024, 8192);
        let p = sift_pg_sys::pg::AllocSetContextCreateInternal(s, c"sift plan part".as_ptr(), 0, 1024, 8192);
        *stream = s.cast();
        *part = p.cast();
        *recovery = sift_pg_base::pg::externs::RecoveryInProgress();
    };
    pub(super) f2e_parallel_finish(shared: *mut c_void, data: *mut *mut core::ffi::c_char, words: *mut u32) => {
        let sb = &mut *shared.cast::<sift_pg_sys::pg::StringInfoData>();
        let pad = ((8 - (sb.len & 7)) & 7) as i32;
        if pad > 0 {
            let zeros = [0u8; 8];
            sift_pg_base::pg::externs::appendBinaryStringInfo(sb, zeros.as_ptr().cast(), pad);
        }
        *data = sb.data;
        *words = (sb.len as u32) / 8;
        crate::c::sift_host_free(shared);
    };
}
