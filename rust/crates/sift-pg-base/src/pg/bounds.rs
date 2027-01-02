//! Access to the static phase and resource tables exported by C (`postgres/rt/session.c`).

use core::ffi::{CStr, c_char, c_int};
use std::sync::OnceLock;

#[repr(transparent)]
#[derive(Copy, Clone, Debug)]
pub struct StaticStr(pub *const c_char);

impl StaticStr {
    pub fn get(self) -> Option<&'static CStr> {
        // SAFETY: `StaticStr` points to static NUL-terminated C string literals in `sift_phases`/`sift_resources`.
        (!self.0.is_null()).then(|| unsafe { CStr::from_ptr(self.0) })
    }
    pub fn text(self) -> &'static CStr {
        self.get().unwrap_or_default()
    }
    pub const fn as_ptr(self) -> *const c_char {
        self.0
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPhase {
    pub id: StaticStr,
    pub budget: c_int,
    pub windows: u64,
    pub operation: StaticStr,
    pub phase: StaticStr,
    pub source: StaticStr,
    pub test_id: StaticStr,
    pub fixture: StaticStr,
    pub entry: StaticStr,
    pub site: StaticStr,
    pub dimensions: StaticStr,
    pub variant: StaticStr,
    pub participants: StaticStr,
    pub lifecycle: StaticStr,
    pub pass: StaticStr,
    pub owners: StaticStr,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftResource {
    pub phase: c_int,
    pub unit: c_int,
    pub kind: c_int,
    pub unit_name: StaticStr,
    pub kind_name: StaticStr,
    pub reduction: c_int,
    pub role: c_int,
    pub id: StaticStr,
    pub expression: StaticStr,
    pub action: StaticStr,
    pub site: StaticStr,
    pub limits: StaticStr,
}

unsafe extern "C" {
    pub safe fn sift_crt_pg_phase_count() -> u64;
    pub safe fn sift_crt_pg_resource_count() -> u64;
    fn sift_crt_pg_phases() -> *const CSiftPhase;
    fn sift_crt_pg_resources() -> *const CSiftResource;
    #[cfg(feature = "testing")]
    pub static mut sift_backend_visits: [u64; 4096];
}

pub fn phases() -> &'static [CSiftPhase] {
    // SAFETY: `sift_crt_pg_phases` returns the static `sift_phases` table of `sift_crt_pg_phase_count()` rows.
    unsafe { crate::guard::opt_slice(sift_crt_pg_phases(), sift_crt_pg_phase_count() as usize) }
}

pub fn resources() -> &'static [CSiftResource] {
    // SAFETY: `sift_crt_pg_resources` returns the static `sift_resources` table of `sift_crt_pg_resource_count()` rows.
    unsafe { crate::guard::opt_slice(sift_crt_pg_resources(), sift_crt_pg_resource_count() as usize) }
}

const FAST_PHASE_SPECS: [(&[u8], &[u8]); 18] = [
    (b"agg.parallel.fold", b"batch_growth.visits"),
    (b"agg.parallel.fold", b"batch_to_local.visits"),
    (b"agg.parallel.fold", b"scan_into.visits"),
    (b"agg.parallel.fold", b"par_scan_morsel.visits"),
    (b"agg.parallel.stream", b"node_begin.visits"),
    (b"agg.parallel.rows", b"scan_reserved_rows.visits"),
    (b"agg.parallel.stream", b"write_page.visits"),
    (b"agg.parallel.stream", b"delete_units.visits"),
    (b"agg.parallel.stream", b"stream_units.visits"),
    (b"agg.parallel.stream", b"reader.visits"),
    (b"table.delta.coverage", b"par_read_cdview.visits"),
    (b"agg.parallel.stream", b"contains_dead.visits"),
    (b"agg.parallel.stream", b"begin_unit.visits"),
    (b"agg.parallel.stream", b"locate.visits"),
    (b"agg.parallel.distinct", b"dist_out_new.visits"),
    (b"agg.parallel.distinct", b"dist_export.visits"),
    (b"agg.topn.execute", b"topn_run.visits"),
    (b"agg.topn.f2.expand", b"frontier.tokens"),
];

/// Resolves `(phase_id, resource_id)` pairs to indices in `resources()`.
pub fn lookup_resource_ids<const N: usize>(specs: [(&[u8], &[u8]); N], default: usize) -> [usize; N] {
    let (phases, resources) = (phases(), resources());
    let mut out = [default; N];
    for (i, res) in resources.iter().enumerate() {
        let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
        let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else {
            continue;
        };
        for (k, &(want_p, want_r)) in specs.iter().enumerate() {
            if p == want_p && rid == want_r {
                out[k] = i;
            }
        }
    }
    out
}

fn fast_phase_table() -> &'static [u64; 19] {
    static TABLE: OnceLock<[u64; 19]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut out = [0u64; 19];
        for (i, phase) in phases().iter().enumerate() {
            if phase.id.get().is_some_and(|s| s.to_bytes() == b"agg.topn.f2.expand") {
                out[18] = i as u64;
                break;
            }
        }
        let ids = lookup_resource_ids(FAST_PHASE_SPECS, 0);
        for (dst, src) in out[..18].iter_mut().zip(ids) {
            *dst = src as u64;
        }
        out
    })
}

/// Records a visit for fast-path phase `index` (`0..17`) and returns the resource/phase ID.
pub fn fast_phase(index: u64) -> u64 {
    let table = fast_phase_table();
    let id = table.get(index as usize).copied().unwrap_or(table[18]);
    #[cfg(feature = "testing")]
    if index < 17 && (id as usize) < 4096 {
        // SAFETY: single-backend visit counter array.
        unsafe {
            sift_backend_visits[id as usize] = sift_backend_visits[id as usize].wrapping_add(1);
        }
    }
    id
}

#[cfg(feature = "testing")]
const ORD_PHASE_SPECS: [&[u8]; 11] = [
    b"grow_run_buffer.visits",
    b"run_room.visits",
    b"finish_run.visits",
    b"write_run_record.visits",
    b"bsort_spill_current_run.visits",
    b"row_buffer.visits",
    b"heap_init_runs.visits",
    b"merge_group.visits",
    b"bsort_materialize_random_file.visits",
    b"bsort_merge_runs.visits",
    b"read_random_row.visits",
];

/// Records a visit for order-merge phase `which` (`0..11`).
pub fn ord_phase_visit(which: u32) {
    #[cfg(feature = "testing")]
    {
        static TABLE: OnceLock<[usize; 11]> = OnceLock::new();
        let table = TABLE.get_or_init(|| {
            let (phases, resources) = (phases(), resources());
            let mut out = [usize::MAX; 11];
            for (i, res) in resources.iter().enumerate() {
                let Some(rid) = res.id.get().map(CStr::to_bytes) else { continue };
                let Some(p) = phases.get(res.phase as usize).and_then(|p| p.id.get()).map(CStr::to_bytes) else {
                    continue;
                };
                if p != b"agg.order.merge" {
                    continue;
                }
                if let Some(k) = ORD_PHASE_SPECS.iter().position(|&want| rid == want) {
                    out[k] = i;
                }
            }
            out
        });
        if let Some(&id) = table.get(which as usize).filter(|&&id| id < 4096) {
            // SAFETY: single-backend visit counter array.
            unsafe {
                sift_backend_visits[id] = sift_backend_visits[id].wrapping_add(1);
            }
        }
    }
    #[cfg(not(feature = "testing"))]
    let _ = which;
}
