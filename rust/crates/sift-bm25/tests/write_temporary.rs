use sift_bm25::write::{Spool, SpoolMark, TemporaryFile};
use sift_page::{ByteSink, ByteSource};

#[test]
fn bytes_are_the_same_in_memory_in_the_file_and_across_both() {
    let dir = std::env::temp_dir();
    let bytes: Vec<u8> = (0..300_000_u32).map(|i| (i * 7 >> 3) as u8).collect();
    for memory in [0, 100_000, 1 << 20] {
        let mut file = TemporaryFile::new(&dir, memory);
        let (first, second) = bytes.split_at(123_457);
        first.chunks(1000).for_each(|part| file.write(part).expect("written"));
        let mark = file.mark().expect("marked");
        second.chunks(4099).for_each(|part| file.write(part).expect("written"));
        assert_eq!((file.tell(), mark), (bytes.len() as u64, SpoolMark(first.len() as u64)));
        let mut read = vec![0; bytes.len()];
        file.reader(SpoolMark::default()).expect("opened").read(0, &mut read).expect("read");
        assert!(read == bytes, "{memory} bytes in memory");
        let mut reader = file.reader(mark).expect("opened");
        let mut part = [0; 5000];
        for at in (0..reader.len() - 5000).step_by(33_333) {
            reader.read(at, &mut part).expect("read");
            assert_eq!(part, second[at as usize..][..5000]);
        }
        assert!(reader.read(reader.len() - 10, &mut [0; 11]).is_err(), "a read past the end");
    }
}

#[test]
fn a_directory_that_is_missing_is_an_error() {
    let mut file = TemporaryFile::new("/nonexistent/sift".as_ref(), 0);
    assert!(file.write(&[1; 70_000]).is_err_and(|why| why.to_string().contains("could not create a temporary file")));
}
