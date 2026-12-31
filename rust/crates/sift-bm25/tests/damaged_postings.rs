use sift_bm25::dict::{SIFT_TERM_ALL_TF1, SIFT_TERM_POS, SIFT_TERM_SPARSE};
use sift_bm25::posting::SiftBmw128;
use sift_bm25::posting::pos_driver::{PosCache, PosIoHost, PosMeta};
use sift_bm25::posting::stream_driver::{PostStreamHost, PostStreamState};
use sift_bm25::posting::tf::CTfPos;
use sift_host::SiftError;

struct Stored(Vec<u8>);

impl Stored {
    fn copy(&self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        let stored = usize::try_from(off).ok().and_then(|off| self.0.get(off..)?.get(..dst.len()));
        dst.copy_from_slice(stored.ok_or_else(|| SiftError::corrupt_index("past the end"))?);
        Ok(())
    }
}

impl PostStreamHost for Stored {
    fn read_bytes(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.copy(off, dst)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    fn decode_tf(&mut self, _: &[u8], _: &[u8], _: &[u8], _: &mut CTfPos, _: u32) {
        unreachable!()
    }

    fn bmw128_ub_scan(&mut self, _: &[SiftBmw128], _: f32, _: f32, _: f32) -> f32 {
        unreachable!()
    }
}

impl PosIoHost for Stored {
    fn read_pos(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError> {
        self.copy(off, dst)
    }
}

/// One more than three spans of 2048, so three restart points.
const DOCUMENTS: u32 = 3 * 2048 + 1;
const HEAD: u64 = 4;
const CODEC_LEN: u64 = 16;

/// A list whose blocks are zeros, and its three restart points: offset, last key, frequencies.
fn list_with_restarts(restarts: [(u64, u64); 3]) -> Stored {
    let mut stored = vec![1, 9, DOCUMENTS as u8 | 0x80, (DOCUMENTS >> 7) as u8];
    stored.resize(CODEC_LEN as usize, 0);
    for (offset, key) in restarts {
        stored.extend([offset.to_le_bytes(), key.to_le_bytes(), [0; 8]].concat());
    }
    stored.resize(stored.len() + DOCUMENTS.div_ceil(8) as usize, 0);
    Stored(stored)
}

fn extend_first_span(mut stored: Stored) -> Result<(), SiftError> {
    let (len, flags) = (stored.0.len() as u64, SIFT_TERM_SPARSE | SIFT_TERM_ALL_TF1);
    let (mut stream, _) = PostStreamState::open(&mut stored, 0, len, CODEC_LEN, DOCUMENTS, 0, 0, flags)?;
    stream.load_list_spans(&mut stored, 0, 0)?;
    stream.list_extend_spans_for_gid(&mut stored, 0).map(|_| ())
}

#[test]
fn a_restart_point_outside_its_list_is_refused() {
    extend_first_span(list_with_restarts([(HEAD, 0), (HEAD, 0), (HEAD, 0)])).unwrap();
    for damaged in [(CODEC_LEN + 1, 0), (u64::MAX, 0), (HEAD - 1, 0), (HEAD, u64::MAX)] {
        let found = extend_first_span(list_with_restarts([(HEAD, 0), damaged, (HEAD, 0)]));
        assert!(found.is_err(), "{damaged:?}");
    }
}

#[test]
fn a_checkpoint_outside_the_positions_of_its_term_is_refused() {
    let read = |checkpoint: u32| {
        let mut stored = Stored([&checkpoint.to_le_bytes()[..], &[7 << 1]].concat());
        let meta = PosMeta { post_off: 0, poslen: 5, df: 1, nck: 1, flags: SIFT_TERM_POS };
        let mut positions = Vec::new();
        PosCache::default().positions(&mut stored, meta, &[], 0, &mut positions).map(|()| positions)
    };
    assert_eq!(read(0).unwrap(), [7]);
    for damaged in [1, 2, u32::MAX] {
        assert!(read(damaged).is_err(), "{damaged}");
    }
}
