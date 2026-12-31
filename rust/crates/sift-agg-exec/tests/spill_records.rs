use sift_agg_exec::spill_records::{RecordHeader, RecordReader, SPILL_BLOCK_BYTES};
use sift_host::SiftError;

fn records() -> Vec<(u64, Vec<u8>)> {
    let lengths =
        [0, 1, 126, 127, 128, 5000, SPILL_BLOCK_BYTES - 1, SPILL_BLOCK_BYTES, 3 * SPILL_BLOCK_BYTES + 7, 0, 40];
    let tags = [0, 1, u64::MAX];
    let body = |len: usize, salt: usize| (0..len).map(|i| (i * 31 + salt) as u8).collect();
    lengths.iter().flat_map(|&len| tags.map(|tag| (tag, body(len, tag as usize % 7)))).collect()
}

fn encoded(records: &[(u64, Vec<u8>)]) -> Vec<u8> {
    records
        .iter()
        .flat_map(|(tag, body)| [RecordHeader::new(*tag, body.len() as u32).as_bytes(), body].concat())
        .collect()
}

fn from<'a>(file: &'a mut &[u8], reads: &'a mut usize) -> impl FnMut(&mut [u8]) -> Result<(), SiftError> + 'a {
    move |dst| {
        *reads += 1;
        let (now, later) = file.split_at_checked(dst.len()).ok_or_else(|| SiftError::invariant("past the end"))?;
        dst.copy_from_slice(now);
        *file = later;
        Ok(())
    }
}

fn read_all(reader: &mut RecordReader, bytes: &[u8]) -> Result<(Vec<(u64, Vec<u8>)>, usize), SiftError> {
    let (mut file, mut reads, mut out) = (bytes, 0, Vec::new());
    reader.restart(bytes.len() as u64);
    while let Some((tag, body)) = reader.next(from(&mut file, &mut reads))? {
        out.push((tag, body.to_vec()));
    }
    Ok((out, reads))
}

#[test]
fn records_come_back_in_order_and_again_after_a_restart() -> Result<(), SiftError> {
    let (want, mut reader) = (records(), RecordReader::default());
    let bytes = encoded(&want);
    for _ in 0..2 {
        assert_eq!(read_all(&mut reader, &bytes)?.0, want);
    }
    assert_eq!(read_all(&mut reader, &[])?, (Vec::new(), 0));
    Ok(())
}

#[test]
fn small_records_share_the_reads_of_the_file() -> Result<(), SiftError> {
    let want: Vec<_> = (1..=10_000u64).map(|tag| (tag, tag.to_ne_bytes().to_vec())).collect();
    let bytes = encoded(&want);
    let (got, reads) = read_all(&mut RecordReader::default(), &bytes)?;
    assert_eq!(got, want);
    assert!(reads <= bytes.len() / (SPILL_BLOCK_BYTES - 17) + 1, "{reads} reads of {} bytes", bytes.len());
    Ok(())
}

#[test]
fn an_unread_record_comes_again() -> Result<(), SiftError> {
    let want = records();
    let bytes = encoded(&want);
    let (mut file, mut reads, mut reader) = (&bytes[..], 0, RecordReader::default());
    reader.restart(bytes.len() as u64);
    for (tag, body) in &want {
        for _ in 0..2 {
            assert_eq!(reader.next(from(&mut file, &mut reads))?, Some((*tag, &body[..])));
            reader.unread();
        }
        assert!(reader.next(from(&mut file, &mut reads))?.is_some());
    }
    assert_eq!(reader.next(from(&mut file, &mut reads))?, None);
    Ok(())
}

#[test]
fn a_partition_that_ends_inside_a_record_is_an_error() {
    let bytes = encoded(&[(7, vec![1; 300])]);
    for cut in 1..bytes.len() {
        assert!(read_all(&mut RecordReader::default(), &bytes[..cut]).is_err(), "cut at {cut}");
    }
}
