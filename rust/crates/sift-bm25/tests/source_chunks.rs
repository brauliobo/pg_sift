use sift_bm25::doc_sort::{DocOccurrence, coalesce_occurrence};
use sift_bm25::source_chunks::{SourceBuffer, source_chunk};
use sift_host::SiftError;

struct Scratch(Vec<u8>);

impl SourceBuffer for Scratch {
    fn grow(&mut self, len: usize) -> Result<&mut [u8], SiftError> {
        self.0.resize(len, 0);
        Ok(&mut self.0)
    }
}

#[test]
fn failed_continuation_never_reaches_tokenizer() {
    let mut scratch = Scratch(Vec::new());
    let mut buf = [0; 4];
    let mut reads = Vec::new();
    let result = source_chunk(12, &mut buf, &mut scratch, |offset, dst| {
        reads.push(offset);
        if offset == 4 {
            return Err(SiftError::invariant("read failed"));
        }
        dst.fill(b'a');
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(reads, [0, 4]);
}

#[test]
fn chunks_keep_complete_words_and_all_bytes() -> Result<(), SiftError> {
    let mut scratch = Scratch(Vec::new());
    for input in [b"ab cd ef".as_slice(), b"abcdefghijkl mnopqrstuv xy", b"abc\xc3\xa9 xyz", b"0123456789"] {
        for size in 1..=input.len() {
            let mut buf = vec![0; size];
            let mut rest = input;
            while !rest.is_empty() {
                let chunk = source_chunk(rest.len(), &mut buf, &mut scratch, |offset, dst| {
                    dst.copy_from_slice(&rest[offset..offset + dst.len()]);
                    Ok(())
                })?;
                assert!(!chunk.is_empty());
                assert!(rest.starts_with(chunk));
                rest = &rest[chunk.len()..];
                assert!(rest.is_empty() || chunk.ends_with(b" "));
            }
        }
    }
    Ok(())
}

#[test]
fn irregular_prefix_occurrences_only_accumulate_frequency() {
    let prefix = [sift_bm25::SIFT_PREFIX_SEP, b'b'];
    let mut run = DocOccurrence::default();
    for pos in [3, 4, 8, 9] {
        assert!(coalesce_occurrence(&mut run, &prefix, pos, false).is_none());
    }
    assert_eq!((run.pos, run.count, run.step), (0, 4, 0));
}

#[test]
fn positioned_words_split_at_a_change_of_stride() {
    let mut run = DocOccurrence::default();
    for pos in [3, 5, 7] {
        assert!(coalesce_occurrence(&mut run, b"bird", pos, true).is_none());
    }
    let first = coalesce_occurrence(&mut run, b"bird", 12, true).unwrap();
    assert_eq!((first.pos, first.count, first.step), (3, 3, 2));
    assert_eq!((run.pos, run.count, run.step), (12, 1, 0));
}
