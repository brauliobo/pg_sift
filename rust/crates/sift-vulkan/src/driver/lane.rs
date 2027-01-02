//! The submissions of a device.
use super::*;

/// The commands and the signals of one submission at a time.
pub struct Lane {
    device: Device,
    layout: Rc<Layout>,
    /// The commands that compute, and those of the other queue that copy first.
    commands: [VkCommandBuffer; 2],
    copied: Owned<VkSemaphore>,
    done: Owned<VkFence>,
    set: VkDescriptorSet,
    /// The buffers that the set names.
    bound: [u64; BINDINGS],
    clock: Option<Owned<VkQueryPool>>,
    /// The number of its last submission.
    submission: u64,
    _pools: [Owned<VkCommandPool>; 2],
    _sets: Owned<VkDescriptorPool>,
}
impl Lane {
    pub fn new(device: &Device, layout: &Rc<Layout>, timed: bool) -> Result<Self, Fault> {
        let inner = &device.0;
        let size = VkDescriptorPoolSize { type_: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, descriptorCount: BINDINGS as u32 };
        // SAFETY: what the structures point to lives over the calls; the pools live as long as what they gave.
        unsafe {
            let pool = |family| {
                device.make(&VkCommandPoolCreateInfo {
                    sType: VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO,
                    flags: VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
                    queueFamilyIndex: family,
                    ..Default::default()
                })
            };
            let pools: [Owned<VkCommandPool>; 2] = [pool(inner.families[0])?, pool(inner.families[1])?];
            let mut commands = [ptr::null_mut(); 2];
            for (pool, commands) in pools.iter().zip(&mut commands) {
                let info = VkCommandBufferAllocateInfo {
                    sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO,
                    commandPool: pool.raw,
                    level: VK_COMMAND_BUFFER_LEVEL_PRIMARY,
                    commandBufferCount: 1,
                    ..Default::default()
                };
                let code = (inner.fns.vkAllocateCommandBuffers)(inner.raw, &info, commands);
                device.check("vkAllocateCommandBuffers", code)?;
            }
            let sets: Owned<VkDescriptorPool> = device.make(&VkDescriptorPoolCreateInfo {
                sType: VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO,
                maxSets: 1,
                poolSizeCount: 1,
                pPoolSizes: &size,
                ..Default::default()
            })?;
            let info = VkDescriptorSetAllocateInfo {
                sType: VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO,
                descriptorPool: sets.raw,
                descriptorSetCount: 1,
                pSetLayouts: &layout.set.raw,
                ..Default::default()
            };
            let mut set = ptr::null_mut();
            let code = (inner.fns.vkAllocateDescriptorSets)(inner.raw, &info, &mut set);
            device.check("vkAllocateDescriptorSets", code)?;
            let clock = VkQueryPoolCreateInfo {
                sType: VK_STRUCTURE_TYPE_QUERY_POOL_CREATE_INFO,
                queryType: VK_QUERY_TYPE_TIMESTAMP,
                queryCount: STAMPS as u32,
                ..Default::default()
            };
            Ok(Self {
                device: device.clone(),
                layout: layout.clone(),
                commands,
                copied: device.make(&VkSemaphoreCreateInfo {
                    sType: VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
                    ..Default::default()
                })?,
                done: device
                    .make(&VkFenceCreateInfo { sType: VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, ..Default::default() })?,
                set,
                bound: [0; BINDINGS],
                clock: timed.then(|| device.make(&clock)).transpose()?,
                submission: 0,
                _pools: pools,
                _sets: sets,
            })
        }
    }
    pub fn is_running(&self) -> bool {
        self.submission > self.device.0.ended.get()
    }
    /// Hands the commands that `body` records to the device, which starts with the uploads among them.
    pub fn submit(&mut self, body: impl FnOnce(&mut Commands<'_>)) -> Result<(), Fault> {
        if self.is_running() {
            return Err(Fault::failed("a lane of the device still runs"));
        }
        self.submission = self.device.0.submitted.get() + 1;
        self.device.0.submitted.set(self.submission);
        let sent = self.record(body).and_then(|uploads| self.send_all(uploads));
        if sent.is_err() {
            self.device.wait_idle();
        }
        sent
    }
    /// Records the commands, and says whether some are for the queue that copies.
    fn record(&mut self, body: impl FnOnce(&mut Commands<'_>)) -> Result<bool, Fault> {
        let device = self.device.clone();
        let fns = &device.0.fns;
        self.begin(0)?;
        let mut commands = Commands { lane: self, uploads: false, wrong: None };
        body(&mut commands);
        commands.barrier(COPY_TO, HOST);
        let (uploads, wrong) = (commands.uploads, commands.wrong.take());
        for &raw in &self.commands[..1 + usize::from(uploads)] {
            // SAFETY: the commands were begun.
            device.check("vkEndCommandBuffer", unsafe { (fns.vkEndCommandBuffer)(raw) })?;
        }
        wrong.map_or(Ok(uploads), Err)
    }
    fn begin(&self, which: usize) -> Result<(), Fault> {
        let info = VkCommandBufferBeginInfo {
            sType: VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO,
            flags: VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT,
            ..Default::default()
        };
        // SAFETY: the lane does not run, so its commands may start anew, which also resets them.
        let code = unsafe { (self.device.0.fns.vkBeginCommandBuffer)(self.commands[which], &info) };
        self.device.check("vkBeginCommandBuffer", code)
    }
    fn send_all(&self, uploads: bool) -> Result<(), Fault> {
        if !uploads {
            return self.send(0, false, true);
        }
        self.send(1, false, false)?;
        // After a failure the signal of the uploads stays without the wait for it, so the lane cannot be used again.
        self.send(0, true, true).inspect_err(|_| self.device.give_up(Status::Lost))
    }
    fn send(&self, which: usize, after_copy: bool, last: bool) -> Result<(), Fault> {
        let inner = &self.device.0;
        let stages = (KERNEL | COPY_FROM).stages;
        let info = VkSubmitInfo {
            sType: VK_STRUCTURE_TYPE_SUBMIT_INFO,
            waitSemaphoreCount: u32::from(after_copy),
            pWaitSemaphores: &self.copied.raw,
            pWaitDstStageMask: &stages,
            commandBufferCount: 1,
            pCommandBuffers: &self.commands[which],
            signalSemaphoreCount: u32::from(!last),
            pSignalSemaphores: &self.copied.raw,
            ..Default::default()
        };
        let fence = if last { self.done.raw } else { ptr::null_mut() };
        let _quiet = Quiet::new();
        // SAFETY: the commands are complete, and what they use lives until the device has run them.
        let code = unsafe { (inner.fns.vkQueueSubmit)(inner.queues[which], 1, &info, fence) };
        self.device.check("vkQueueSubmit", code)
    }
    /// Waits for the submission. When `cancelled` says so it stops to wait, and the submission goes on.
    pub fn wait(&mut self, cancelled: &dyn Fn() -> bool) -> Result<(), Fault> {
        let device = &self.device;
        let (inner, start) = (&device.0, Instant::now());
        while self.is_running() {
            if cancelled() {
                return Err(Fault { status: Status::Cancelled, why: "the query was cancelled".into() });
            }
            // SAFETY: the fence is the one of the submission; once signaled, nothing waits for it.
            let (code, reset) = unsafe {
                let code =
                    (inner.fns.vkWaitForFences)(inner.raw, 1, &self.done.raw, VK_TRUE, WAIT_SLICE.as_nanos() as u64);
                let reset = (code == VK_SUCCESS).then(|| (inner.fns.vkResetFences)(inner.raw, 1, &self.done.raw));
                (code, reset)
            };
            if code != VK_TIMEOUT {
                device.check("vkWaitForFences", code)?;
                // A queue ends its submissions in order, so all before this one are done too.
                inner.ended.set(self.submission);
                if let Some(code) = reset {
                    device.check("vkResetFences", code)?;
                }
            } else if start.elapsed() > WAIT_TOTAL {
                device.give_up(Status::Timeout);
                let why = format!("a submission did not finish in {} ms", WAIT_TOTAL.as_millis());
                return Err(Fault { status: Status::Timeout, why });
            }
        }
        Ok(())
    }
    /// What the clock of the device said at each `Commands::stamp` of the submission that ended.
    pub fn stamps(&self) -> Option<[u64; STAMPS]> {
        let (inner, clock) = (&self.device.0, self.clock.as_ref()?);
        let mut stamps = [0u64; STAMPS];
        // SAFETY: the array has one word for each of the queries.
        let code = unsafe {
            (inner.fns.vkGetQueryPoolResults)(
                inner.raw,
                clock.raw,
                0,
                STAMPS as u32,
                size_of_val(&stamps),
                stamps.as_mut_ptr().cast(),
                size_of::<u64>() as u64,
                VK_QUERY_RESULT_64_BIT,
            )
        };
        (code == VK_SUCCESS).then_some(stamps)
    }
    /// Names `buffers` in the set of the lane, which does not run.
    fn name_buffers(&mut self, buffers: [&Buffer; BINDINGS]) {
        let ids = buffers.map(|buffer| buffer.id);
        if self.bound == ids {
            return;
        }
        self.bound = ids;
        let ranges = buffers.map(|buffer| VkDescriptorBufferInfo {
            buffer: buffer.raw.raw,
            offset: 0,
            range: VK_WHOLE_SIZE as u64,
        });
        let writes: [_; BINDINGS] = core::array::from_fn(|i| VkWriteDescriptorSet {
            sType: VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET,
            dstSet: self.set,
            dstBinding: i as u32,
            descriptorCount: 1,
            descriptorType: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            pBufferInfo: &ranges[i],
            ..Default::default()
        });
        let inner = &self.device.0;
        // SAFETY: the set is not in use, and the buffers live.
        unsafe { (inner.fns.vkUpdateDescriptorSets)(inner.raw, BINDINGS as u32, writes.as_ptr(), 0, ptr::null()) };
    }
}

/// The commands of a submission while they are recorded. A command outside of its buffer makes the whole submission fail.
pub struct Commands<'a> {
    lane: &'a mut Lane,
    uploads: bool,
    wrong: Option<Fault>,
}
impl Commands<'_> {
    fn take(&self, buffer: &Buffer) -> VkBuffer {
        buffer.used.set(self.lane.submission);
        buffer.raw.raw
    }
    /// A copy that runs before all other commands, in the queue that only copies when the device has one.
    pub fn upload(&mut self, from: &Buffer, to: &mut Buffer, bytes: u64) {
        let which = usize::from(self.lane.device.splits_copies());
        if which == 1 && !self.uploads {
            match self.lane.begin(which) {
                Ok(()) => self.uploads = true,
                Err(fault) => {
                    self.wrong = Some(fault);
                    return;
                }
            }
        }
        self.copy_in(which, from, to, &[piece(0, 0, bytes)]);
    }
    pub fn copy(&mut self, from: &Buffer, to: &mut Buffer, pieces: &[VkBufferCopy]) {
        self.copy_in(0, from, to, pieces);
    }
    fn copy_in(&mut self, which: usize, from: &Buffer, to: &mut Buffer, pieces: &[VkBufferCopy]) {
        let fits = |start: u64, piece: &VkBufferCopy, buffer: &Buffer| {
            piece.size > 0 && start.checked_add(piece.size).is_some_and(|end| end <= buffer.bytes)
        };
        if pieces.is_empty() || !pieces.iter().all(|p| fits(p.srcOffset, p, from) && fits(p.dstOffset, p, to)) {
            self.wrong = Some(Fault::failed("a copy is outside of its buffers"));
            return;
        }
        let (from, to, copy) = (self.take(from), self.take(to), self.lane.device.0.fns.vkCmdCopyBuffer);
        // SAFETY: every piece is inside of both buffers, which are not the same one.
        unsafe { copy(self.lane.commands[which], from, to, pieces.len() as u32, pieces.as_ptr()) };
    }
    /// Sets each word of a part of the buffer to `word`.
    pub fn fill(&mut self, buffer: &mut Buffer, start: u64, bytes: u64, word: u32) {
        let inside = start.checked_add(bytes).is_some_and(|end| end <= buffer.bytes);
        if !inside || bytes == 0 || !start.is_multiple_of(4) || !bytes.is_multiple_of(4) {
            self.wrong = Some(Fault::failed("a fill is outside of its buffer"));
            return;
        }
        let raw = self.take(buffer);
        // SAFETY: the part is inside of the buffer and made of whole words.
        unsafe { (self.lane.device.0.fns.vkCmdFillBuffer)(self.lane.commands[0], raw, start, bytes, word) };
    }
    /// What `before` names is done, and seen by what `after` names, before that starts.
    pub fn barrier(&mut self, before: Sync, after: Sync) {
        let memory = VkMemoryBarrier {
            sType: VK_STRUCTURE_TYPE_MEMORY_BARRIER,
            srcAccessMask: before.access,
            dstAccessMask: after.access,
            ..Default::default()
        };
        // SAFETY: the barrier names no buffer or image.
        unsafe {
            (self.lane.device.0.fns.vkCmdPipelineBarrier)(
                self.lane.commands[0],
                before.stages,
                after.stages,
                0,
                1,
                &memory,
                0,
                ptr::null(),
                0,
                ptr::null(),
            );
        }
    }
    /// The buffers of the kernels that follow. Those that the host sees are read only in the kernels.
    pub fn bind(&mut self, buffers: [&Buffer; BINDINGS]) {
        self.lane.name_buffers(buffers);
        for buffer in buffers {
            self.take(buffer);
        }
        // SAFETY: the set has the layout of every pipeline.
        unsafe {
            (self.lane.device.0.fns.vkCmdBindDescriptorSets)(
                self.lane.commands[0],
                VK_PIPELINE_BIND_POINT_COMPUTE,
                self.lane.layout.pipeline.raw,
                0,
                1,
                &self.lane.set,
                0,
                ptr::null(),
            );
        }
    }
    /// Runs `groups` workgroups of the kernel.
    pub fn dispatch(&mut self, kernel: &Pipeline, groups: u32, words: [u32; 4]) {
        let fns = &self.lane.device.0.fns;
        // SAFETY: the pipeline has this layout, and the four words are what it takes. The shaders stay inside of the buffers
        // for a job that `plan` accepted.
        unsafe {
            (fns.vkCmdBindPipeline)(self.lane.commands[0], VK_PIPELINE_BIND_POINT_COMPUTE, kernel.0.raw);
            (fns.vkCmdPushConstants)(
                self.lane.commands[0],
                self.lane.layout.pipeline.raw,
                VK_SHADER_STAGE_COMPUTE_BIT,
                0,
                PUSH_BYTES,
                words.as_ptr().cast(),
            );
            (fns.vkCmdDispatch)(self.lane.commands[0], groups, 1, 1);
        }
    }
    /// Notes the time at which everything before is done, when the lane has a clock. The first one of a submission is 0.
    pub fn stamp(&mut self, which: u32) {
        let (fns, Some(clock)) = (&self.lane.device.0.fns, &self.lane.clock) else {
            return;
        };
        // SAFETY: the queries are reset before the first of them is written.
        unsafe {
            if which == 0 {
                (fns.vkCmdResetQueryPool)(self.lane.commands[0], clock.raw, 0, STAMPS as u32);
            }
            (fns.vkCmdWriteTimestamp)(self.lane.commands[0], VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT, clock.raw, which);
        }
    }
}
