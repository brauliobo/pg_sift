use sift_abi::varint::put_varint;
use sift_bm25::dict::{SIFT_TERM_POS, SIFT_TERM_POS2};
use sift_bm25::posting::pos_driver::{PosCache, PosIoHost, PosMeta, PosReaderState};
use sift_bm25::posting::posblk::{SIFT_POS_EVERY, posblk_put};
use sift_host::SiftError;

struct Stored(Vec<u8>);

impl PosIoHost for Stored {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let stored = self.0.get(off as usize..).and_then(|rest| rest.get(..dst.len()));
        dst.copy_from_slice(stored.ok_or_else(|| SiftError::corrupt_index("past the end"))?);
        Ok(())
    }
}

fn record(positions: &[u32]) -> Vec<u8> {
    let mut out = Vec::new();
    put_varint(&mut out, (u64::from(positions[0]) << 1) | u64::from(positions.len() > 1));
    if positions.len() > 1 {
        put_varint(&mut out, positions.len() as u64 - 2);
        positions.windows(2).for_each(|pair| put_varint(&mut out, u64::from(pair[1] - pair[0] - 1)));
    }
    out
}

fn store(documents: &[Vec<u32>]) -> (Stored, PosMeta) {
    let (mut checkpoints, mut blocks) = (Vec::new(), Vec::new());
    for block in documents.chunks(SIFT_POS_EVERY) {
        checkpoints.extend((blocks.len() as u32).to_le_bytes());
        let records: Vec<u8> = block.iter().flat_map(|positions| record(positions)).collect();
        posblk_put(&records, block.len(), &mut blocks).unwrap();
    }
    let nck = documents.len().div_ceil(SIFT_POS_EVERY) as u32;
    let stored = [checkpoints, blocks].concat();
    let flags = SIFT_TERM_POS | SIFT_TERM_POS2;
    let meta = PosMeta { post_off: 0, poslen: stored.len() as u64, df: documents.len() as u32, nck, flags };
    (Stored(stored), meta)
}

/// Blocks of one position, of many, of more than a window of the reader, and one that is stored as it is.
fn documents() -> Vec<Vec<u32>> {
    let block = |document: &dyn Fn(u32) -> Vec<u32>| (0..SIFT_POS_EVERY as u32).map(document).collect::<Vec<_>>();
    let mut documents = block(&|i| vec![i * 3]);
    documents.extend(block(&|i| (0..=i).map(|n| i + n * 200 + n % 5 * 30).collect()));
    documents.extend(block(&|i| (0..20_000).map(|n| i + n * 2).collect()));
    documents.extend(block(&|i| vec![if i == 7 { 1 << 27 } else { i }]));
    documents.push(vec![5, 6, 900]);
    documents
}

#[test]
fn positions_of_any_document_are_read_in_any_order() {
    let documents = documents();
    let (mut stored, meta) = store(&documents);
    let (mut cache, mut positions) = (PosCache::default(), vec![1]);
    for step in [1, 31, 33, 64, 100] {
        for rank in (0..documents.len()).map(|n| n * step % documents.len()) {
            cache.positions(&mut stored, meta, &[], rank as u32, &mut positions).unwrap();
            assert_eq!(positions, documents[rank], "document {rank}");
        }
    }
}

#[test]
fn records_are_read_one_after_another_and_by_number() {
    let documents = documents();
    let (mut stored, meta) = store(&documents);
    let mut reader = PosReaderState::open(meta, &[]);
    for (rank, positions) in documents.iter().enumerate() {
        assert_eq!(reader.next_record(&mut stored).unwrap(), record(positions), "document {rank}");
    }
    assert!(reader.next_record(&mut stored).is_err());
    for rank in [40, 3, 100, 70, 69, 128] {
        assert_eq!(reader.record_at(&mut stored, rank).unwrap(), record(&documents[rank as usize]), "document {rank}");
    }
}
