//! A job, its answer and the names of chunks reach the other side whole, however the pages cut them.
use sift_gpu::job::{Answer, Chunk, DeadRows, Granule, Job, JobSpec, NO_CHUNK, Outcome, Report, Status};
use sift_gpu::vk_types::{SIFT_VK_MAXCOLS, SIFT_VK_RETRY_WORDS, SiftVkKey};
use sift_gpu::wire::{Arrived, JobShape, Parcel, read_keys};

fn key(at: u32) -> SiftVkKey {
    let rel = u64::from(at) << 33;
    SiftVkKey { spc: 1, db: 2, rel, part_id: at, col_id: 3, part_gen: 4, granule_id: at + 5, flags: 6 }
}
/// What arrives when each page has `page` bytes.
fn send(mut parcel: Parcel<'_>, page: usize) -> Vec<u8> {
    let (total, mut got, mut paper) = (parcel.left(), Vec::new(), vec![0xAA; page]);
    while parcel.left() > 0 {
        let used = parcel.fill(&mut paper);
        assert!(used > 0 && used <= page);
        got.extend_from_slice(&paper[..used]);
    }
    assert_eq!(got.len(), total);
    got
}

#[test]
fn a_job_arrives_whole() {
    let bodies: Vec<Vec<u8>> = [0, 1, 7, 8, 1000].map(|len| (0..len).map(|at| at as u8).collect()).into();
    let mut chunks: Vec<Chunk<'_>> = (0..)
        .zip(&bodies)
        .map(|(at, body)| Chunk {
            key: key(at),
            bytes: Some(body),
            enc: at,
            nrows: 9,
            base: -5,
            w: 4,
            ..Chunk::default()
        })
        .collect();
    chunks.push(Chunk { key: key(77), vlen: 3, rawlen: 12, flags: 1, nnonnull: 2, ..Chunk::default() });
    let dead: DeadRows = core::array::from_fn(|at| at as u32 * 3);
    let mut cols = [NO_CHUNK; SIFT_VK_MAXCOLS];
    (cols[0], cols[2]) = (4, 5);
    let granules = [
        Granule { id: 10, nrows: 100, dead: None, cols: [NO_CHUNK; SIFT_VK_MAXCOLS] },
        Granule { id: 11, nrows: 200, dead: Some(&dead), cols },
    ];
    let (ops, pool) = ([1, 2, 3, 4, 5, 6, 7, 8], [9, 10, 11]);
    let spec = JobSpec { naggs: 2, ..JobSpec::default() };
    let job = Job { spec, ops: &ops, pool: &pool, granules: &granules, chunks: &chunks };
    for page in [8, 24, 1024, 1 << 20] {
        let bytes = send(Parcel::job(&job), page);
        let arrived = Arrived::read(&JobShape::of(&job), &bytes).expect("the job is whole");
        let granules = arrived.granules();
        let got = arrived.job(spec, &granules);
        assert_eq!(format!("{got:?}"), format!("{job:?}"), "pages of {page} bytes");
        assert!(Arrived::read(&JobShape::of(&job), &bytes[..bytes.len() - 8]).is_none());
    }
}

fn words(answer: Parcel<'_>) -> Vec<i64> {
    send(answer, 256).as_chunks().0.iter().map(|&word| i64::from_ne_bytes(word)).collect()
}
#[test]
fn an_answer_of_bytes_arrives_whole() {
    for len in [0, 1, 7, 8, 9, 300] {
        let bytes: Vec<u8> = (1..=len).map(|at| at as u8 | 1).collect();
        let words = words(Parcel::bytes(bytes.clone()));
        let report =
            Report::new(Status::Ok, String::new(), Answer::default(), words, 0, 0).expect("the answer is whole");
        assert_eq!(report.bytes().take(bytes.len()).collect::<Vec<_>>(), bytes);
    }
}

#[test]
fn an_answer_arrives_whole() {
    let accs: Vec<i64> = (0..1000).map(|at| at * at - 7).collect();
    let candidates = [[1, 2], [3, i64::MIN]];
    let retry: Vec<u64> = (0..2 * SIFT_VK_RETRY_WORDS as u64).map(|at| at << 40).collect();
    let answer = Answer { groups: 5, ..Answer::default() };
    let outcome = Outcome {
        status: Status::Partial,
        why: String::new(),
        answer,
        accs: &accs,
        candidates: &candidates,
        retry: &retry,
    };
    let words = words(Parcel::answer(&outcome));
    assert!(Report::new(Status::Partial, String::new(), answer, words.clone(), accs.len(), 2000).is_none());
    let sent = Report::new(Status::Partial, String::new(), answer, words, accs.len(), 2).expect("the answer is whole");
    for report in [sent, Report::from(outcome)] {
        assert_eq!((report.accs(), report.candidates()), (&accs[..], &candidates[..]));
        assert_eq!(report.retry().flatten().collect::<Vec<_>>(), retry);
    }
}

#[test]
fn keys_arrive_whole() {
    let keys: Vec<_> = (0..100).map(key).collect();
    assert_eq!(read_keys(&send(Parcel::keys(&keys), 64)), keys);
}

#[test]
fn the_device_reads_compacted_parts_that_are_here() {
    use sift_gpu::part_refusal;
    assert_eq!(part_refusal(2, false), None);
    assert!(part_refusal(0, false).is_some_and(|why| why.contains("level 0")));
    assert!(part_refusal(2, true).is_some_and(|why| why.contains("object storage")));
}
