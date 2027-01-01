//! The devices of the host, and what a device keeps between jobs: chunks, tables, and that it failed.
mod common;
use common::chunks::Encoding;
use common::oracle::{compare, expect, place};
use common::program::*;
use common::*;
use sift_gpu::job::Status;
use sift_gpu::vk_consts::*;
use sift_gpu::vk_types::*;
use sift_vulkan::adapter::{choose, list};
use sift_vulkan::{Gpu, Seat};

#[test]
fn a_device_is_chosen_by_number_name_or_bus() {
    let found = list().expect("a list of devices");
    let at = |selector: &str| choose(&found, selector, true).map(std::ptr::from_ref);
    for (number, device) in found.iter().enumerate() {
        assert_eq!(at(&number.to_string()), Some(std::ptr::from_ref(device)));
        assert!(choose(&found, &device.name, true).is_some_and(|other| other.name == device.name));
        if let Some((bus, slot)) = device.bus {
            assert!(choose(&found, &format!("{bus:x}:{slot:x}"), true).is_some_and(|other| other.bus == device.bus));
        }
    }
    assert_eq!(at("no such device"), None);
    let best = choose(&found, "", true).expect("a device");
    let same = found
        .iter()
        .filter(|other| other.refused.is_none() && other.kind == best.kind && other.memory >> 30 == best.memory >> 30);
    same.for_each(|other| assert!(other.link_gbps <= best.link_gbps, "{} has a faster link", other.name));
}

fn sums(rows: &[usize], columns: usize) -> (Data, Case) {
    let mut rng = Rng(0x7777);
    let column = |rows: usize, rng: &mut Rng| (0..rows).map(|_| Some(rng.next() as i64)).collect();
    let granules = rows.iter().map(|&rows| (0..columns).map(|_| column(rows, &mut rng)).collect()).collect();
    let loads: Vec<Op> = (0..columns).map(|at| load(at as u32, at, I64)).collect();
    let case =
        (0..columns).fold(Case::new(SIFT_VK_UNGROUPED, columns, &loads), |case, at| case.summary(at as u8, false));
    (Data::new(granules, |_, _| Encoding::new("for", SIFT_VK_ENC_INT_FOR)), case)
}
fn resident(gpu: &Gpu, data: &Data) -> usize {
    let keys: Vec<SiftVkKey> = data.view(data.granules.len()).chunks.iter().map(|chunk| chunk.key).collect();
    gpu.resident(&keys).iter().filter(|&&is| is == 1).count()
}
#[test]
fn chunks_stay_on_the_device_and_old_ones_make_room() {
    let mut gpu = open(16);
    let (few, case) = sums(&[8192; 4], 2);
    assert_eq!(resident(&gpu, &few), 0);
    for (uploaded, found) in [(8, 0), (0, 8)] {
        few.run(&mut gpu, &case, |out| {
            assert_eq!((out.answer.chunks_uploaded, out.answer.chunks_resident), (uploaded, found), "{}", out.why);
        });
    }
    assert_eq!(resident(&gpu, &few), 8);
    let (many, case) = sums(&[8192; 160], 2);
    let expected = expect(&many, &case);
    for round in 0..3 {
        many.run(&mut gpu, &case, |out| compare(&format!("larger than the cache, {round}"), &case, &expected, &out));
    }
    assert!(gpu.set_cache(32 << 20));
    assert!(resident(&gpu, &many) > 0, "a larger cache keeps the chunks");
    many.run(&mut gpu, &case, |out| compare("a larger cache", &case, &expected, &out));
    assert!(gpu.release(true));
    assert_eq!(resident(&gpu, &many), 0);
    many.run(&mut gpu, &case, |out| compare("after its memory was given back", &case, &expected, &out));
}
#[test]
fn a_chunk_that_the_device_lost_is_asked_for() {
    let mut gpu = open(16);
    let (data, case) = sums(&[100; 2], 1);
    let mut view = data.view(2);
    view.chunks[1].bytes = None;
    assert_eq!(gpu.run(&view.job(&case), &|| false).status, Status::NeedBytes);
    data.check(&mut gpu, "with its bytes", &case);
    assert_eq!(gpu.run(&view.job(&case), &|| false).status, Status::Ok, "both are there now");
}
#[test]
fn a_job_that_is_cancelled_leaves_the_device_usable() {
    let mut gpu = open(16);
    let (data, case) = sums(&[8192; 4], 1);
    assert_eq!(gpu.run(&data.view(4).job(&case), &|| true).status, Status::Cancelled);
    assert!(gpu.is_usable());
    data.check(&mut gpu, "the next job", &case);
}
#[test]
fn a_device_that_failed_is_opened_again() {
    let (data, case) = sums(&[4096; 2], 1);
    let selector = std::env::var("SIFT_TEST_GPU").unwrap_or_default();
    let mut seat = Seat::default();
    for (status, next) in [(Status::Lost, Status::Lost), (Status::Timeout, Status::Failed)] {
        let gpu = seat.follow(&selector, true, 64 << 20).expect("a device");
        data.check(gpu, "a new device", &case);
        gpu.fail_next = Some(status);
        assert_eq!(data.run(gpu, &case, |out| out.status), status);
        assert!(!gpu.is_usable());
        assert_eq!(data.run(gpu, &case, |out| out.status), next, "it runs no more jobs");
    }
    assert!(seat.follow("no such device", true, 64 << 20).is_err());
}

/// WHERE v32 > `above`, with a table of the relation `relation`.
fn tabled(granules: usize, relation: u64, above: i64, is_sum: bool) -> Case {
    let ops = [load(0, V32, I64), load(1, DOUBLE, F64), compare_constant(I64, 1, 0, above, GT)];
    let kinds = if is_sum { [SIFT_VK_AK_SUM_I, SIFT_VK_AK_SUM_F] } else { [SIFT_VK_AK_MAX, SIFT_VK_AK_MIN_F] };
    let mut case = Case::new(SIFT_VK_UNGROUPED, COLUMNS, &ops).filter(1).count_rows();
    case = case.agg(kinds[0], 0, NONE).agg(kinds[1], 1, NONE);
    case.spec.tab = SiftVkTabKey {
        rel: relation,
        manifest_gen: 1,
        col_mask: [(1 << COLUMNS) - 1, 0, 0, 0],
        granules: granules as u64,
        ..SiftVkTabKey::default()
    };
    case
}
/// Runs the job on the first granules; gives whether its table was there and whether chunks were sent.
fn run_tabled(gpu: &mut Gpu, data: &Data, granules: usize, name: &str, case: &Case) -> (bool, bool) {
    let part = Data { granules: data.granules[..granules].iter().map(copy).collect() };
    let expected = expect(&part, case);
    let view = data.view(granules);
    let out = gpu.run(&view.job(case), &|| false);
    compare(name, case, &expected, &out);
    (out.answer.found_table, out.answer.chunks_uploaded > 0)
}
fn copy(rows: &Rows) -> Rows {
    Rows { count: rows.count, dead: rows.dead.clone(), columns: rows.columns.clone(), chunks: Vec::new() }
}
#[test]
fn a_table_of_the_chunks_stays_until_they_go() {
    let mut gpu = open(16);
    let gpu = &mut gpu;
    let mut rng = Rng(0x7AB);
    let data = base(&mut rng, &[8192, 8192, 8192, 8192, 4099, 5001]);
    let first = tabled(6, 77, 0, true);
    assert_eq!(run_tabled(gpu, &data, 6, "the first job", &first), (false, true));
    assert_eq!(run_tabled(gpu, &data, 6, "the same job", &first), (true, false));
    assert_eq!(run_tabled(gpu, &data, 6, "another program", &tabled(6, 77, 400, false)), (true, false));
    assert_eq!(run_tabled(gpu, &data, 5, "fewer granules", &tabled(5, 77, 0, true)), (false, false));
    assert_eq!(run_tabled(gpu, &data, 6, "another relation", &tabled(6, 78, 0, true)), (false, false));
    assert_eq!(run_tabled(gpu, &data, 6, "its table", &tabled(6, 78, 0, true)), (true, false));
    let big = base(&mut rng, &[8192; 100]);
    let _ = run_tabled(gpu, &big, 100, "larger than the cache", &tabled(100, 79, 0, true));
    assert_eq!(run_tabled(gpu, &data, 6, "the chunks again", &first), (false, true));
    assert_eq!(run_tabled(gpu, &data, 6, "their table", &first), (true, false));
    assert!(gpu.set_cache(16 << 20));
    assert_eq!(run_tabled(gpu, &data, 6, "a cache of the same size", &first), (true, false));
    let most = gpu.caps().table_bytes;
    assert!(gpu.fit_cache(most) && gpu.fit_cache(0));
    let _ = run_tabled(gpu, &data, 6, "after a job took the room of the cache", &first);
}
#[test]
fn a_kept_table_names_the_granules_of_a_sampled_top_n() {
    const GRANULES: i64 = 20;
    const ROWS: i64 = 32;
    let mut gpu = open(16);
    let granule = |at: i64| vec![(at * ROWS..(at + 1) * ROWS).map(Some).collect()];
    let data = Data::new((0..GRANULES).map(granule).collect(), |_, _| Encoding::new("for", SIFT_VK_ENC_INT_FOR));
    let mut case = Case::new(SIFT_VK_TOPN, 1, &[load(0, 0, I64)]);
    (case.spec.topn_desc, case.spec.topn_k, case.spec.max_cand) = (true, 8, 8 * ROWS as u32);
    case.spec.tab.rel = 81;
    for is_kept in [false, true] {
        data.run(&mut gpu, &case, |out| {
            assert_eq!((out.status, out.candidates.len(), out.answer.found_table), (Status::Ok, 8, is_kept));
            for (at, &[key, tag]) in out.candidates.iter().enumerate() {
                assert_eq!((key, place(tag).1), (GRANULES * ROWS - 1 - at as i64, GRANULES as usize - 1));
            }
        });
    }
}
