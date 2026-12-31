use sift_abi::pg::BLCKSZ;
use sift_host::SiftError;
use sift_page::{ByteSink, ByteSource};

use super::positions::encode_block;
use super::workspace::{Spool, Workspace, read_all};
use crate::posting::pos_driver::{KeySpoolHost, KeySpoolReader, keyspool_add_all, keyspool_encode_list};
use crate::posting::postw_driver::{EmittedTermMeta, PostwHost, SpoolSlot};

const SLOTS: usize = 15;
const LARGEST: u64 = u32::MAX as u64;
const LARGEST_64: u64 = 256 << 30;

/// Parts of the largest term that do not fit in memory.
#[derive(Debug)]
pub(super) struct TermSpools<S> {
    slots: [Option<S>; SLOTS],
    slot_memory: usize,
    keys: Option<Keys<S>>,
    records: Option<S>,
}

impl<S> Default for TermSpools<S> {
    fn default() -> Self {
        Self { slots: [const { None }; SLOTS], slot_memory: 0, keys: None, records: None }
    }
}

#[derive(Debug)]
struct Keys<S> {
    spool: S,
    count: u32,
    last: u64,
    max_offset: u32,
    reader: Option<KeySpoolReader>,
}

/// Where the rest of a long position record comes from. It answers 0 at the end.
pub(super) type ReadRecord<'a> = &'a mut dyn FnMut(&mut [u8]) -> Result<usize, SiftError>;

/// Writes the postings of terms to `out`.
pub(super) struct TermOut<'a, 'r, B, W: Workspace> {
    pub(super) out: &'a mut B,
    pub(super) work: &'a W,
    pub(super) spools: &'a mut TermSpools<W::Spool>,
    pub(super) record: Option<ReadRecord<'r>>,
}

fn missing() -> SiftError {
    SiftError::invariant("sift: a part of a term is not in its temporary file")
}

impl<B: ByteSink, W: Workspace> TermOut<'_, '_, B, W> {
    fn slot(&mut self, slot: SpoolSlot) -> Result<&mut W::Spool, SiftError> {
        self.spools.slots[slot as usize].as_mut().ok_or_else(missing)
    }

    fn take(&mut self, slot: SpoolSlot) -> Result<W::Spool, SiftError> {
        self.spools.slots[slot as usize].take().ok_or_else(missing)
    }

    fn keys(&mut self) -> Result<&mut Keys<W::Spool>, SiftError> {
        self.spools.keys.as_mut().ok_or_else(missing)
    }
}

impl<B: ByteSink, W: Workspace> PostwHost for TermOut<'_, '_, B, W> {
    fn blob_max(&self, fmt64: bool) -> u64 {
        if fmt64 { LARGEST_64 } else { LARGEST }
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        self.work.check()
    }

    fn sw_tell(&self) -> u64 {
        self.out.tell()
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.out.write(data)
    }

    fn sw_write_spool(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let spool = self.take(slot)?;
        self.out.append(&mut read_all(&spool)?)
    }

    fn sw_write_spool32(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        let spool = self.take(slot)?;
        let mut wide = read_all(&spool)?;
        let mut bytes = [0; BLCKSZ];
        for at in (0..wide.len()).step_by(BLCKSZ) {
            let part = &mut bytes[..(wide.len() - at).min(BLCKSZ as u64) as usize];
            wide.read(at, part)?;
            let narrow: Vec<u8> = part.as_chunks::<8>().0.iter().flat_map(|wide| wide[..4].iter().copied()).collect();
            self.out.write(&narrow)?;
        }
        Ok(())
    }

    fn spool_init(
        &mut self,
        pool_budget: usize,
        keys_budget: usize,
        fmt11: bool,
        fmt64: bool,
        haspos: bool,
        pos_share: usize,
    ) -> Result<(), SiftError> {
        use SpoolSlot::{Bmw, Ckpt, Gs, ListTfRestarts, Pos, Rows, TfCkpts, Windir};
        *self.spools = TermSpools { slot_memory: pool_budget / SLOTS, ..TermSpools::default() };
        let spool = self.work.spool(keys_budget)?;
        self.spools.keys = Some(Keys { spool, count: 0, last: 0, max_offset: 1, reader: None });
        [Gs, Rows].into_iter().try_for_each(|slot| self.spool_open_slot(slot))?;
        if fmt11 {
            [Windir, TfCkpts, ListTfRestarts].into_iter().try_for_each(|slot| self.spool_open_slot(slot))?;
        }
        if fmt64 {
            self.spool_open_slot(Bmw)?;
        }
        if haspos {
            self.spool_open_slot(Ckpt)?;
            self.spools.slots[Pos as usize] = Some(self.work.spool(pos_share)?);
        }
        Ok(())
    }

    fn spool_open_slot(&mut self, slot: SpoolSlot) -> Result<(), SiftError> {
        self.spools.slots[slot as usize] = Some(self.work.spool(self.spools.slot_memory)?);
        Ok(())
    }

    fn spool_write(&mut self, slot: SpoolSlot, data: &[u8]) -> Result<(), SiftError> {
        self.slot(slot)?.write(data)
    }

    fn spool_close(&mut self, slot: SpoolSlot) {
        self.spools.slots[slot as usize] = None;
    }

    fn spool_finish_cleanup(&mut self) {
        *self.spools = TermSpools::default();
    }

    fn ks_add(&mut self, keys: &[u64]) -> Result<(), SiftError> {
        let all = self.keys()?;
        let (mut last, mut max_offset) = (all.last, all.max_offset);
        keyspool_add_all(&mut ListOut::of(&mut all.spool), keys, &mut last, &mut max_offset)?;
        (all.last, all.max_offset, all.count) = (last, max_offset, all.count + keys.len() as u32);
        Ok(())
    }

    fn ks_spilled(&self) -> bool {
        false
    }

    fn ks_spool_gate(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    fn ks_read_begin(&mut self) -> Result<(), SiftError> {
        let keys = self.keys()?;
        keys.reader = Some(KeySpoolReader::open(&mut ListOut::of(&mut keys.spool), keys.count)?);
        Ok(())
    }

    fn ks_read_group(&mut self, group: &mut [u64]) -> Result<usize, SiftError> {
        let keys = self.keys()?;
        let reader = keys.reader.as_mut().ok_or_else(missing)?;
        let mut list = ListOut::of(&mut keys.spool);
        list.read = list.keys.tell() - reader.left;
        reader.next_group(&mut list, group)
    }

    fn ks_encode_list(&mut self, write_sw: bool, has_tf: bool, has_out: bool) -> Result<u64, SiftError> {
        let TermSpools { slots, keys, .. } = &mut *self.spools;
        let keys = keys.as_mut().ok_or_else(missing)?;
        let [.., frequencies, _, _, _, restarts] = slots;
        let mut list = ListOut::of(&mut keys.spool);
        list.out = write_sw.then_some(&mut *self.out as &mut dyn ByteSink);
        list.frequencies = frequencies.as_ref();
        list.restarts = restarts.as_mut();
        keyspool_encode_list(&mut list, keys.count, keys.max_offset, write_sw, has_tf, has_out)
    }

    fn ks_close(&mut self) {
        self.spools.keys = None;
    }

    fn rawfile_reset_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.spools.records.insert(self.work.spool(0)?).write(data)
    }

    fn rawfile_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.spools.records.as_mut().ok_or_else(missing)?.write(data)
    }

    fn rawfile_stream_to_pos(&mut self, _rawlen: usize, n: u32) -> Result<usize, SiftError> {
        let records = self.spools.records.take().ok_or_else(missing)?;
        encode_block(n, &records, self.spools.slots[SpoolSlot::Pos as usize].as_mut().ok_or_else(missing)?, self.work)
    }

    fn rawfile_close(&mut self) {
        self.spools.records = None;
    }

    fn on_header(&mut self, _info: &mut EmittedTermMeta, _inline_pos: Option<&[u8]>) -> Result<bool, SiftError> {
        Ok(false)
    }

    fn read_pos_source(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        self.record.as_mut().map_or(Ok(0), |read| read(dst))
    }
}

/// The keys of one term, on their way into a list of postings.
struct ListOut<'a, S> {
    keys: &'a mut S,
    read: u64,
    out: Option<&'a mut dyn ByteSink>,
    frequencies: Option<&'a S>,
    frequencies_read: u64,
    restarts: Option<&'a mut S>,
}

impl<'a, S> ListOut<'a, S> {
    fn of(keys: &'a mut S) -> Self {
        Self { keys, read: 0, out: None, frequencies: None, frequencies_read: 0, restarts: None }
    }
}

impl<S: Spool> KeySpoolHost for ListOut<'_, S> {
    fn spool_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.keys.write(data)
    }

    fn spool_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        read_all(self.keys)?.read(self.read, dst)?;
        self.read += dst.len() as u64;
        Ok(())
    }

    fn spool_rewind(&mut self) -> Result<(), SiftError> {
        self.read = 0;
        Ok(())
    }

    fn spool_len(&self) -> u64 {
        self.keys.tell()
    }

    fn sw_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.out.as_mut().ok_or_else(missing)?.write(data)
    }

    fn tf_restarts_rewind(&mut self) -> Result<(), SiftError> {
        self.frequencies_read = 0;
        Ok(())
    }

    fn tf_restarts_read(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        read_all(self.frequencies.ok_or_else(missing)?)?.read(self.frequencies_read, dst)?;
        self.frequencies_read += dst.len() as u64;
        Ok(())
    }

    fn out_restarts_write(&mut self, data: &[u8]) -> Result<(), SiftError> {
        self.restarts.as_mut().ok_or_else(missing)?.write(data)
    }
}
