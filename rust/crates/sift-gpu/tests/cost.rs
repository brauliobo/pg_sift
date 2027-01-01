//! The cost model of `sift.gpu = auto` against the measurements it was fitted to, on a card with 12.3 GB/s to the host.
use sift_gpu::cost::{GpuCostInput, SIFT_GPU_MARGIN, gpu_cost_cpu_ms, gpu_cost_gpu_ms};
use sift_gpu::vk_types::{VkFinish, VkMode};

/// The columns, the operations, the keys and the aggregates of a job.
type Shape = [u32; 4];
struct Point {
    name: &'static str,
    cpu: GpuCostInput,
    device: GpuCostInput,
    cpu_ms: f64,
    warm_ms: f64,
    /// With no chunk on the device.
    cold_ms: Option<f64>,
    /// The model does not know the distinct values, and says the most that the CPU can take.
    is_bound: bool,
}
fn scan(mode: VkMode, fast: bool, rows: f64, megabytes: f64, groups: f64, shape: Shape) -> GpuCostInput {
    let [ncols, nops, nkeys, naggs] = shape;
    GpuCostInput {
        mode,
        fast,
        rows,
        scan_rows: rows,
        enc_bytes: megabytes * 1e6,
        cold_share: 0.0,
        pcie_gbps: 12.29,
        groups,
        ncols,
        nops,
        nkeys,
        naggs,
        ..GpuCostInput::default()
    }
}
/// The words of a hash table of two million places.
fn table(keys: u32, aggs: u32) -> f64 {
    2_097_152.0 * f64::from(keys + 3 + 3 * aggs)
}
/// The same job on both, the CPU with three workers beside the leader.
fn parallel(name: &'static str, job: GpuCostInput, [cpu_ms, warm_ms, cold_ms]: [f64; 3]) -> Point {
    let cpu = GpuCostInput { parallel_workers: 3, ..job };
    let table_words = if job.mode == VkMode::Hash { table(job.nkeys, job.naggs) } else { 0.0 };
    let device = GpuCostInput { table_words, ..cpu };
    Point { name, cpu, device, cpu_ms, warm_ms, cold_ms: Some(cold_ms), is_bound: false }
}
fn points() -> Vec<Point> {
    use VkMode::{Dense, Hash, TopN, Ungrouped};
    let mut points = Vec::new();
    for (rows, megabytes, times) in [
        (
            10_002_432.0,
            [67.0, 68.0, 63.0, 67.0, 29.0],
            [[20.2, 0.9, 47.7], [21.0, 1.8, 43.2], [444.0, 44.1, 85.7], [22.0, 9.3, 52.7], [8.0, 4.0, 32.2]],
        ),
        (
            50_003_968.0,
            [332.0, 339.0, 314.0, 332.0, 144.0],
            [[91.4, 2.8, 261.0], [85.8, 5.9, 192.0], [1253.0, 131.0, 277.0], [100.3, 40.2, 212.0], [40.9, 16.1, 111.0]],
        ),
    ] {
        let jobs = [
            ("ungrouped", scan(Ungrouped, true, rows, megabytes[0], 1.0, [3, 4, 0, 5])),
            ("dense", scan(Dense, true, rows, megabytes[1], 101.0, [3, 3, 1, 3])),
            ("hash", scan(Hash, true, rows, megabytes[2], 1e6, [4, 4, 2, 3])),
            ("expression", scan(Ungrouped, false, rows, megabytes[3], 1.0, [3, 10, 0, 4])),
            ("top 100", scan(TopN, false, rows, megabytes[4], 1.0, [1, 1, 0, 0])),
        ];
        points.extend(jobs.into_iter().zip(times).map(|((name, job), times)| parallel(name, job, times)));
    }
    let hash = |fast, rows, megabytes, groups, shape| scan(Hash, fast, rows, megabytes, groups, shape);
    let million = 1e6;
    let ends = |finish, job: GpuCostInput| GpuCostInput { finish, table_words: table(job.nkeys, job.naggs), ..job };
    let distinct = |job: GpuCostInput| GpuCostInput { dist_pairs: million, ..job };
    let one = |name, cpu, device, cpu_ms, warm_ms| Point {
        name,
        cpu,
        device,
        cpu_ms,
        warm_ms,
        cold_ms: None,
        is_bound: false,
    };
    let count = one(
        "count distinct",
        distinct(scan(Ungrouped, true, million, 6.7, 1.0, [1, 1, 0, 0])),
        ends(VkFinish::Count, hash(true, million, 6.7, 1e6, [1, 1, 1, 0])),
        18.7,
        3.2,
    );
    points.push(Point { is_bound: true, ..count });
    points.push(one(
        "count distinct by group",
        distinct(scan(Dense, true, million, 13.0, 5000.0, [2, 2, 1, 0])),
        ends(VkFinish::DenseCount, hash(true, million, 13.0, 1e6, [2, 2, 2, 0])),
        91.3,
        8.1,
    ));
    for (name, job, cpu_ms, warm_ms) in [
        ("top 10 of 100 thousand groups", hash(true, million, 6.7, 1e5, [1, 1, 1, 1]), 25.0, 7.0),
        ("top 10 of a million groups", hash(true, million, 6.7, 1e6, [1, 1, 1, 1]), 106.9, 14.5),
        ("top 10 of a million groups of two keys", hash(false, million, 22.0, 1e6, [4, 4, 2, 3]), 247.5, 22.8),
    ] {
        points.push(one(name, job, ends(VkFinish::TopK, job), cpu_ms, warm_ms));
    }
    for (name, job, cpu_ms) in [
        ("filtered strings of 34 granules", hash(false, 278_528.0, 4.0, 1e4, [5, 6, 5, 1]), 3.1),
        ("a filtered pair of 11 granules", hash(false, 90_112.0, 1.0, 1e3, [3, 4, 2, 1]), 1.2),
    ] {
        let device = GpuCostInput { table_words: table(job.nkeys, job.naggs) / 128.0, ..job };
        points.push(one(name, job, device, cpu_ms, 5.4));
    }
    points
}

/// Whether the device wins by the margin; `None` within a third of it, where the measurements do not say.
fn device_wins(cpu_ms: f64, device_ms: f64) -> Option<bool> {
    let ratio = cpu_ms / (device_ms * SIFT_GPU_MARGIN);
    (ratio <= 0.75 || ratio >= 1.33).then_some(ratio > 1.0)
}
#[test]
fn the_model_agrees_with_the_measurements() {
    for point in points() {
        let name = point.name;
        let near = |what: &str, model: f64, measured: f64| {
            assert!((0.5..=2.0).contains(&(model / measured)), "{name}, {what}: {model:.1} ms, measured {measured} ms");
        };
        let cpu_ms = gpu_cost_cpu_ms(&point.cpu);
        if point.is_bound {
            assert!(cpu_ms >= point.cpu_ms, "{name}: {cpu_ms:.1} ms is no bound of {} ms", point.cpu_ms);
        } else {
            near("CPU", cpu_ms, point.cpu_ms);
        }
        for (what, cold_share, measured) in [("warm", 0.0, Some(point.warm_ms)), ("cold", 1.0, point.cold_ms)] {
            let Some(measured) = measured else {
                continue;
            };
            let device_ms = gpu_cost_gpu_ms(&GpuCostInput { cold_share, ..point.device });
            near(what, device_ms, measured);
            if let Some(wins) = device_wins(point.cpu_ms, measured) {
                assert_eq!(cpu_ms > device_ms * SIFT_GPU_MARGIN, wins, "{name}, {what}: the choice");
            }
        }
    }
}
