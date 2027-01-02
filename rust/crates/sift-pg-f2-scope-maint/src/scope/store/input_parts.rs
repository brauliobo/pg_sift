use super::SIFT_PAGE_PAYLOAD;
use super::common::host_palloc;
use super::pg::sift_pg_file_set_start;
use super::pg_leaf::sift_host_current_mcxt;
use super::spool::get_or_open;
use crate::cube::abi::{record_bytes, record_bytes_mut};
use core::ffi::CStr;
use core::ops::Deref;
use core::ptr::{self, NonNull};
use core::slice;
use sift_abi::HostMemCtx;
use sift_f2_scope_store::hooks_exec::{InputSliceSummary, input_slice_accum_part};
use sift_host::SiftError;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::{FileSetRef, SharedSpill, SpillFile, SpillPos};
use sift_pg_base::zero::FromZeros;
const LOCAL: usize = 12;
const INPUT_PARTS_FILE: &CStr = c"parts";
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(crate) struct CScopeInputPart {
    pub d: CSiftPartDesc,
    pub part_id: u64,
    pub base: u32,
    pub _pad: u32,
}
sift_pg_f2_storage::records! { CScopeInputPart { d, part_id, base, _pad } }
sift_pg_base::from_zeros!(CScopeInputPart);
/// The parts that a scope summary reads. More than `LOCAL` of them are in a file that other processes can open.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeInput {
    files: [u32; size_of::<sift_pg_sys::pg::FileSet>() / 4],
    local: [CScopeInputPart; LOCAL],
    nparts: u32,
    pub has_l0: bool,
    pub(crate) sums: InputSliceSummary,
    pub frontier: *const CScopeInput,
}
impl CScopeInput {
    pub(crate) fn nparts(&self) -> u32 {
        self.nparts
    }
    fn open(&self) -> Result<SpillFile, SiftError> {
        // SAFETY: an input with more parts than `local` holds comes from a writer, which started the file set.
        SpillFile::open_in(unsafe { FileSetRef::from_raw(NonNull::from(&self.files).cast()) }, INPUT_PARTS_FILE)
    }
    /// Part `i`. `file` stays open for the next call, and `next` is the part at its position.
    pub(crate) fn part_at(
        &self,
        i: u32,
        file: &mut Option<SpillFile>,
        next: &mut u32,
    ) -> Result<CScopeInputPart, SiftError> {
        if self.nparts as usize <= LOCAL {
            return Ok(self.local[i as usize]);
        }
        if file.is_none() {
            *next = 0;
        }
        let file = get_or_open(file, || self.open())?;
        if *next != i {
            file.seek(SpillPos::after(u64::from(i) * size_of::<CScopeInputPart>() as u64))?;
        }
        let mut part = CScopeInputPart::new_zeroed();
        file.read(record_bytes_mut(slice::from_mut(&mut part)))?;
        *next = i + 1;
        Ok(part)
    }
    /// Calls `each` with the first `take` parts.
    pub(crate) fn each_part(
        &self,
        take: u32,
        mut each: impl FnMut(&CScopeInputPart) -> Result<(), SiftError>,
    ) -> Result<(), SiftError> {
        let (mut file, mut next) = (None, 0);
        (0..take).try_for_each(|i| each(&self.part_at(i, &mut file, &mut next)?))
    }
}
/// A new input in the memory context that was current when it began.
pub(crate) struct InputWriter<'m> {
    input: NonNull<CScopeInput>,
    memory: *mut HostMemCtx,
    file: Option<SharedSpill<'m>>,
}
impl InputWriter<'_> {
    /// # Safety
    /// The current memory context outlives the writer.
    pub(crate) fn new() -> Result<Self, SiftError> {
        let input = NonNull::new(host_palloc(size_of::<CScopeInput>(), false)?.cast::<CScopeInput>());
        let input = input.ok_or_else(|| SiftError::invariant("a scope input without memory"))?;
        let empty = CScopeInput {
            files: FromZeros::new_zeroed(),
            local: FromZeros::new_zeroed(),
            nparts: 0,
            has_l0: false,
            sums: InputSliceSummary::default(),
            frontier: ptr::null(),
        };
        // SAFETY: the memory has room for the input, and the context outlives the writer.
        unsafe { input.write(empty) };
        Ok(Self { input, memory: sift_host_current_mcxt().cast(), file: None })
    }
    /// Marks the input as one with rows that are in no part yet, or as a slice of `frontier`.
    pub(crate) fn note(&mut self, has_l0: bool, frontier: *const CScopeInput) {
        // SAFETY: the input is this writer's.
        let input = unsafe { self.input.as_mut() };
        (input.has_l0, input.frontier) = (input.has_l0 | has_l0, frontier);
    }
    crate::scope::store::pg::pg_safe_methods! {
        pub(crate) put(&mut self, d: CSiftPartDesc, part_id: u64) -> Result<(), SiftError> => {
            // SAFETY: the input is this writer's.
            let input = { self.input.as_mut() };
            let page = SIFT_PAGE_PAYLOAD as u64;
            let base =
                input_slice_accum_part(&mut input.sums, d.part_gen, d.nrows, d.nbytes, d.ngranules, part_id, page);
            let part = CScopeInputPart { d, part_id, base, _pad: 0 };
            let at = input.nparts as usize;
            input.nparts += 1;
            if let Some(place) = input.local.get_mut(at) {
                *place = part;
                return Ok(());
            }
            let (input, memory) = (self.input, self.memory);
            let file = get_or_open(&mut self.file, || {
                // SAFETY: the context that removes the files when it ends holds the input too.
                let file = SharedSpill::create_in(
                    { sift_pg_file_set_start(&mut (*input.as_ptr()).files, sift_pg_base::pg::context(memory)) }?,
                    INPUT_PARTS_FILE,
                )?;
                // SAFETY: the input is this writer's.
                file.write(record_bytes({ &input.as_ref().local }))?;
                Ok(file)
            })?;
            file.write(record_bytes(slice::from_ref(&part)))
        };
    }
    /// The input, with a file that everyone can open.
    pub(crate) fn finish(self) -> Result<*mut CScopeInput, SiftError> {
        self.file.map_or(Ok(()), SharedSpill::finish)?;
        Ok(self.input.as_ptr())
    }
}
impl Deref for InputWriter<'_> {
    type Target = CScopeInput;
    fn deref(&self) -> &CScopeInput {
        // SAFETY: the input is this writer's.
        unsafe { self.input.as_ref() }
    }
}
