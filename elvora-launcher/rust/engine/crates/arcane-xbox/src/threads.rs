//! Guest threads and the objects they synchronise on.
//!
//! A guest thread is a real host thread: it runs its own interpreter over the shared
//! [`SharedSpace`], so two guest threads make progress concurrently instead of the runtime
//! pretending to schedule them on one stack. Every memory access takes the space lock, so a
//! guest cell is never observed half-written.
//!
//! What is modelled and what is not:
//!
//! * Lifecycle, stacks, per-thread TLS blocks, join and exit results are real.
//! * Mutexes, events and semaphores block and wake the calling host thread through a condition
//!   variable, with a deadline.
//! * Priority is recorded but not applied: macOS gives no portable per-thread priority for this
//!   use, and the guest's priority classes do not map one-to-one. It is metadata until the
//!   runtime has evidence a title depends on it.
//! * Guest code creates and waits on threads through the kernel32 dispatch
//!   (`dispatch::ThreadRuntime`); [`Scheduler`] is the runtime-side primitive it uses, not an API
//!   the guest calls directly.
//!
//! A guest thread that executes `hlt` finishes normally and its `rax` becomes the exit result. An
//! interpreter error finishes it as failed with the error's text.

use arcane_cpu::{CpuError, Interpreter, Memory, RunResult};
use arcane_mem::{Protection, Region, RegionKind, SharedSpace};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// How many threads a scheduler may own at once.
pub const MAX_THREADS: usize = 64;
/// The default stack, in guest pages.
pub const DEFAULT_STACK_PAGES: u64 = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadState {
    Created,
    Running,
    Finished,
    Failed,
}

impl ThreadState {
    pub fn label(self) -> &'static str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Finished => "finished",
            Self::Failed => "failed",
        }
    }
}

#[derive(Clone, Debug)]
pub struct ThreadSpec {
    pub name: String,
    pub entry: u64,
    pub stack_pages: u64,
    /// Recorded guest priority. See the module note: not applied to the host thread.
    pub priority: i32,
    pub instruction_limit: u64,
}

impl ThreadSpec {
    pub fn new(name: impl Into<String>, entry: u64) -> Self {
        Self {
            name: name.into(),
            entry,
            stack_pages: DEFAULT_STACK_PAGES,
            priority: 0,
            instruction_limit: u64::MAX,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadStatus {
    pub id: u32,
    pub name: String,
    pub state: ThreadState,
    pub entry: u64,
    pub stack_top: u64,
    pub tls_block: Option<u64>,
    pub instructions: u64,
    pub exit_code: Option<u64>,
    pub failure: Option<String>,
}

#[derive(Debug)]
pub enum ThreadError {
    TooManyThreads(usize),
    NoThread(u32),
    Space(arcane_mem::SpaceError),
    Io(std::io::Error),
    Poisoned,
    NoSuchObject(u32),
    /// The object was already owned or signalled and the deadline passed.
    TimedOut,
    WrongObject,
    SemaphoreFull,
    Spawn(String),
    Tls(crate::tls::TlsError),
}

impl std::fmt::Display for ThreadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooManyThreads(limit) => {
                write!(f, "the scheduler already owns {limit} thread(s)")
            }
            Self::NoThread(id) => write!(f, "no guest thread {id}"),
            Self::Space(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Poisoned => f.write_str("a scheduler lock is poisoned"),
            Self::NoSuchObject(handle) => write!(f, "no synchronisation object {handle}"),
            Self::TimedOut => f.write_str("the wait deadline passed"),
            Self::WrongObject => f.write_str("the handle is a different kind of object"),
            Self::SemaphoreFull => f.write_str("the semaphore is already at its maximum"),
            Self::Spawn(message) => write!(f, "the host could not create the thread: {message}"),
            Self::Tls(error) => write!(f, "tls: {error}"),
        }
    }
}

impl std::error::Error for ThreadError {}

impl From<arcane_mem::SpaceError> for ThreadError {
    fn from(error: arcane_mem::SpaceError) -> Self {
        Self::Space(error)
    }
}

impl From<crate::tls::TlsError> for ThreadError {
    fn from(error: crate::tls::TlsError) -> Self {
        Self::Tls(error)
    }
}

impl From<std::io::Error> for ThreadError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitResult {
    Acquired,
    TimedOut,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SyncObject {
    Mutex { owner: Option<u32> },
    Event { manual: bool, signaled: bool },
    Semaphore { count: u32, max: u32 },
}

#[derive(Clone, Debug, Default)]
struct SyncState {
    objects: HashMap<u32, SyncObject>,
    next_handle: u32,
}

/// The shared memory adapter a guest thread's interpreter runs on.
pub(crate) struct ThreadMemory(pub(crate) Arc<SharedSpace>);

impl Memory for ThreadMemory {
    fn read(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        self.0
            .with(|space| {
                space
                    .read(address, length)
                    .map_err(|_| CpuError::Memory {
                        rip: address,
                        length,
                    })
                    .map(|bytes| out.copy_from_slice(bytes))
            })
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?
    }

    fn write(&mut self, address: u64, bytes: &[u8]) -> Result<(), CpuError> {
        let length = bytes.len();
        crate::loader::watch_write(address, bytes);
        self.0
            .with(|space| {
                space.write(address, bytes).map_err(|_| CpuError::Memory {
                    rip: address,
                    length,
                })
            })
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?
    }

    fn fetch(&self, address: u64, out: &mut [u8]) -> Result<(), CpuError> {
        let length = out.len();
        self.0
            .with(|space| {
                space
                    .fetch(address, length)
                    .map_err(|_| CpuError::Memory {
                        rip: address,
                        length,
                    })
                    .map(|bytes| out.copy_from_slice(bytes))
            })
            .map_err(|_| CpuError::Memory {
                rip: address,
                length,
            })?
    }

    fn executable_epoch_handle(&self) -> Option<Arc<std::sync::atomic::AtomicU64>> {
        self.0.epoch_handle()
    }

    fn shared_space(&self) -> Option<Arc<SharedSpace>> {
        Some(Arc::clone(&self.0))
    }
}

struct ThreadRecord {
    status: ThreadStatus,
    handle: Option<std::thread::JoinHandle<ThreadOutcome>>,
    stack: Option<Region>,
    tls: Option<Region>,
}

struct ThreadOutcome {
    result: Result<RunResult, String>,
}

/// Owns every guest thread and the objects they wait on.
pub struct Scheduler {
    space: Arc<SharedSpace>,
    threads: Mutex<Vec<ThreadRecord>>,
    sync: Arc<(Mutex<SyncState>, Condvar)>,
    next_id: AtomicU32,
}

impl Scheduler {
    pub fn new(space: Arc<SharedSpace>) -> Self {
        Self {
            space,
            threads: Mutex::new(Vec::new()),
            sync: Arc::new((Mutex::new(SyncState::default()), Condvar::new())),
            next_id: AtomicU32::new(1),
        }
    }

    pub fn space(&self) -> &Arc<SharedSpace> {
        &self.space
    }

    /// Spawns a host thread that starts at `spec.entry` with a fresh stack.
    ///
    /// `tls` installs a per-thread TLS block initialised from the image's template; the block is
    /// released when the thread is joined.
    pub fn spawn(
        &self,
        spec: ThreadSpec,
        tls: Option<&crate::tls::TlsLayout>,
    ) -> Result<u32, ThreadError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        {
            let threads = self.threads.lock().map_err(|_| ThreadError::Poisoned)?;
            if threads.len() >= MAX_THREADS {
                return Err(ThreadError::TooManyThreads(MAX_THREADS));
            }
        }
        let (stack, tls_block) =
            self.space
                .with(|space| -> Result<(Region, Option<Region>), ThreadError> {
                    let stack = space.allocate(
                        spec.stack_pages.max(1) * arcane_mem::GUEST_PAGE,
                        arcane_mem::GUEST_PAGE,
                        Protection::ReadWrite,
                        RegionKind::Stack,
                        &format!("stack {id}"),
                    )?;
                    let tls_block = match tls {
                        Some(layout) => Some(layout.new_thread_block(space, &format!("tls {id}"))?),
                        None => None,
                    };
                    Ok((stack, tls_block))
                })??;
        let stack_top = stack.start + stack.len - 0x28;
        let entry = spec.entry;

        let memory = Arc::clone(&self.space);
        let shared_sync = Arc::clone(&self.sync);
        let name = if spec.name.is_empty() {
            format!("guest-{id}")
        } else {
            spec.name.clone()
        };
        let limit = spec.instruction_limit.max(1);
        let thread_name = name.clone();
        let handle = std::thread::Builder::new()
            .name(thread_name)
            .spawn(move || {
                let state = shared_sync
                    .0
                    .lock()
                    .map(|_| ())
                    .map_err(|_| "the scheduler lock is poisoned".to_owned())
                    .err();
                let mut interpreter = Interpreter::new()
                    .with_instruction_limit(limit)
                    .with_stack_top(stack_top);
                let result = match state {
                    Some(error) => Err(error),
                    None => interpreter
                        .execute(&mut ThreadMemory(memory), entry)
                        .map_err(|error| error.to_string()),
                };
                ThreadOutcome { result }
            })
            .map_err(|error| ThreadError::Spawn(error.to_string()))?;

        let record = ThreadRecord {
            status: ThreadStatus {
                id,
                name,
                state: ThreadState::Running,
                entry,
                stack_top,
                tls_block: tls_block.as_ref().map(|block| block.start),
                instructions: 0,
                exit_code: None,
                failure: None,
            },
            handle: Some(handle),
            stack: Some(stack),
            tls: tls_block,
        };
        self.threads
            .lock()
            .map_err(|_| ThreadError::Poisoned)?
            .push(record);
        Ok(id)
    }

    /// Waits for a thread, records its result and releases its stack and TLS block.
    pub fn join(&self, id: u32) -> Result<ThreadStatus, ThreadError> {
        let (handle, stack, tls) = {
            let mut threads = self.threads.lock().map_err(|_| ThreadError::Poisoned)?;
            let index = threads
                .iter()
                .position(|record| record.status.id == id)
                .ok_or(ThreadError::NoThread(id))?;
            let record = &mut threads[index];
            let handle = record.handle.take().ok_or(ThreadError::NoThread(id))?;
            (handle, record.stack.take(), record.tls.take())
        };
        let outcome = handle
            .join()
            .map_err(|_| ThreadError::Spawn("the guest thread panicked".to_owned()))?;
        let status = {
            let mut threads = self.threads.lock().map_err(|_| ThreadError::Poisoned)?;
            let record = threads
                .iter_mut()
                .find(|record| record.status.id == id)
                .ok_or(ThreadError::NoThread(id))?;
            match outcome.result {
                Ok(run) => {
                    record.status.state = ThreadState::Finished;
                    record.status.instructions = run.instructions;
                    record.status.exit_code = Some(run.state.rax());
                }
                Err(message) => {
                    record.status.state = ThreadState::Failed;
                    record.status.failure = Some(message);
                }
            }
            record.status.clone()
        };
        // Release the thread's memory only after it has stopped.
        let mut released = Vec::new();
        if let Some(stack) = stack {
            released.push(stack);
        }
        if let Some(tls) = tls {
            released.push(tls);
        }
        if !released.is_empty() {
            self.space.with(|space| {
                for region in released {
                    let _ = space.unmap(region.start);
                }
            })?;
        }
        Ok(status)
    }

    pub fn status(&self, id: u32) -> Result<ThreadStatus, ThreadError> {
        self.threads
            .lock()
            .map_err(|_| ThreadError::Poisoned)?
            .iter()
            .find(|record| record.status.id == id)
            .map(|record| record.status.clone())
            .ok_or(ThreadError::NoThread(id))
    }

    pub fn statuses(&self) -> Result<Vec<ThreadStatus>, ThreadError> {
        Ok(self
            .threads
            .lock()
            .map_err(|_| ThreadError::Poisoned)?
            .iter()
            .map(|record| record.status.clone())
            .collect())
    }

    // MARK: Synchronisation objects

    fn with_objects<R>(&self, body: impl FnOnce(&mut SyncState) -> R) -> Result<R, ThreadError> {
        let mut state = self.sync.0.lock().map_err(|_| ThreadError::Poisoned)?;
        Ok(body(&mut state))
    }

    fn allocate_handle(state: &mut SyncState, object: SyncObject) -> u32 {
        let handle = state.next_handle + 1;
        state.next_handle = handle;
        state.objects.insert(handle, object);
        handle
    }

    pub fn create_mutex(&self) -> Result<u32, ThreadError> {
        self.with_objects(|state| Self::allocate_handle(state, SyncObject::Mutex { owner: None }))
    }

    pub fn create_event(&self, manual: bool, signaled: bool) -> Result<u32, ThreadError> {
        self.with_objects(|state| {
            Self::allocate_handle(state, SyncObject::Event { manual, signaled })
        })
    }

    pub fn create_semaphore(&self, count: u32, max: u32) -> Result<u32, ThreadError> {
        if max == 0 || count > max {
            return Err(ThreadError::SemaphoreFull);
        }
        self.with_objects(|state| {
            Self::allocate_handle(state, SyncObject::Semaphore { count, max })
        })
    }

    /// Acquires a mutex or decrements a semaphore, waiting up to `timeout`.
    pub fn acquire(
        &self,
        handle: u32,
        thread: u32,
        timeout: Duration,
    ) -> Result<WaitResult, ThreadError> {
        let (lock, condition) = &*self.sync;
        let mut state = lock.lock().map_err(|_| ThreadError::Poisoned)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let object = state
                .objects
                .get_mut(&handle)
                .ok_or(ThreadError::NoSuchObject(handle))?;
            match object {
                SyncObject::Mutex { owner } => {
                    if owner.is_none() {
                        *owner = Some(thread);
                        return Ok(WaitResult::Acquired);
                    }
                }
                SyncObject::Semaphore { count, .. } => {
                    if *count > 0 {
                        *count -= 1;
                        return Ok(WaitResult::Acquired);
                    }
                }
                SyncObject::Event { .. } => return Err(ThreadError::WrongObject),
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(WaitResult::TimedOut);
            }
            let (next, timed_out) = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .map_err(|_| ThreadError::Poisoned)?;
            state = next;
            if timed_out.timed_out() {
                return Ok(WaitResult::TimedOut);
            }
        }
    }

    pub fn release(&self, handle: u32, thread: u32) -> Result<(), ThreadError> {
        let (lock, condition) = &*self.sync;
        let mut state = lock.lock().map_err(|_| ThreadError::Poisoned)?;
        let object = state
            .objects
            .get_mut(&handle)
            .ok_or(ThreadError::NoSuchObject(handle))?;
        match object {
            SyncObject::Mutex { owner } => {
                if *owner != Some(thread) {
                    return Err(ThreadError::WrongObject);
                }
                *owner = None;
            }
            SyncObject::Semaphore { count, max } => {
                if *count >= *max {
                    return Err(ThreadError::SemaphoreFull);
                }
                *count += 1;
            }
            SyncObject::Event { .. } => return Err(ThreadError::WrongObject),
        }
        condition.notify_all();
        Ok(())
    }

    /// Waits for an event, resetting a manual event only when `reset` is asked for.
    pub fn wait_event(
        &self,
        handle: u32,
        timeout: Duration,
        reset: bool,
    ) -> Result<WaitResult, ThreadError> {
        let (lock, condition) = &*self.sync;
        let mut state = lock.lock().map_err(|_| ThreadError::Poisoned)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            let object = state
                .objects
                .get_mut(&handle)
                .ok_or(ThreadError::NoSuchObject(handle))?;
            match object {
                SyncObject::Event { manual, signaled } => {
                    if *signaled {
                        if reset && !*manual {
                            *signaled = false;
                        }
                        return Ok(WaitResult::Acquired);
                    }
                }
                _ => return Err(ThreadError::WrongObject),
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return Ok(WaitResult::TimedOut);
            }
            let (next, timed_out) = condition
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .map_err(|_| ThreadError::Poisoned)?;
            state = next;
            if timed_out.timed_out() {
                // Check once more: the event may have been signalled as the deadline passed.
                if let Some(SyncObject::Event { signaled: true, .. }) = state.objects.get(&handle) {
                    if reset {
                        if let Some(SyncObject::Event { manual, signaled }) =
                            state.objects.get_mut(&handle)
                        {
                            if !*manual {
                                *signaled = false;
                            }
                        }
                    }
                    return Ok(WaitResult::Acquired);
                }
                return Ok(WaitResult::TimedOut);
            }
        }
    }

    pub fn set_event(&self, handle: u32) -> Result<(), ThreadError> {
        let (lock, condition) = &*self.sync;
        let mut state = lock.lock().map_err(|_| ThreadError::Poisoned)?;
        match state
            .objects
            .get_mut(&handle)
            .ok_or(ThreadError::NoSuchObject(handle))?
        {
            SyncObject::Event { signaled, .. } => *signaled = true,
            _ => return Err(ThreadError::WrongObject),
        }
        condition.notify_all();
        Ok(())
    }

    pub fn reset_event(&self, handle: u32) -> Result<(), ThreadError> {
        self.with_objects(|state| match state.objects.get_mut(&handle) {
            Some(SyncObject::Event { signaled, .. }) => {
                *signaled = false;
                Ok(())
            }
            Some(_) => Err(ThreadError::WrongObject),
            None => Err(ThreadError::NoSuchObject(handle)),
        })?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arcane_mem::GuestSpace;
    use std::sync::mpsc;
    use std::time::Instant;

    const BASE: u64 = 0x1_0000_0000;

    /// A tiny guest program: `mov eax, <value>; hlt`.
    fn write_program(space: &mut GuestSpace, at: u64, value: u32) {
        let mut code = Vec::new();
        code.push(0xb8);
        code.extend_from_slice(&value.to_le_bytes());
        code.push(0xf4);
        space
            .map(
                at,
                0x1000,
                Protection::ReadExecute,
                RegionKind::Image,
                "code",
                Some(&code),
            )
            .expect("code");
    }

    fn space() -> Arc<SharedSpace> {
        let mut space = GuestSpace::reserve(BASE, 0x10_0000).expect("space");
        write_program(&mut space, BASE, 0x2a);
        write_program(&mut space, BASE + 0x2000, 0x2b);
        Arc::new(SharedSpace::new(space))
    }

    #[test]
    fn two_guest_threads_run_on_real_host_threads() {
        let shared = space();
        let scheduler = Scheduler::new(Arc::clone(&shared));
        let first = scheduler
            .spawn(ThreadSpec::new("first", BASE), None)
            .expect("spawn");
        let second = scheduler
            .spawn(ThreadSpec::new("second", BASE + 0x2000), None)
            .expect("spawn");
        let first = scheduler.join(first).expect("join");
        let second = scheduler.join(second).expect("join");
        assert_eq!(first.state, ThreadState::Finished);
        assert_eq!(first.exit_code, Some(0x2a));
        assert_eq!(second.exit_code, Some(0x2b));
        assert_ne!(first.stack_top, second.stack_top);
        // The stacks are returned to the space after joining.
        assert!(shared
            .with(|space| space.region_named("stack 1").is_none())
            .unwrap());
        assert!(scheduler.statuses().unwrap().len() == 2);
    }

    #[test]
    fn a_mutex_blocks_until_its_owner_releases_it() {
        let scheduler = Scheduler::new(space());
        let mutex = scheduler.create_mutex().expect("mutex");
        assert_eq!(
            scheduler
                .acquire(mutex, 1, Duration::from_millis(10))
                .unwrap(),
            WaitResult::Acquired
        );
        assert_eq!(
            scheduler
                .acquire(mutex, 2, Duration::from_millis(20))
                .unwrap(),
            WaitResult::TimedOut
        );
        scheduler.release(mutex, 1).expect("release");
        assert_eq!(
            scheduler
                .acquire(mutex, 2, Duration::from_millis(20))
                .unwrap(),
            WaitResult::Acquired
        );
        // A thread that does not own it cannot release it.
        assert!(scheduler.release(mutex, 1).is_err());
    }

    #[test]
    fn an_event_wakes_a_waiter() {
        let scheduler = Arc::new(Scheduler::new(space()));
        let event = scheduler.create_event(false, false).expect("event");
        let (sender, receiver) = mpsc::channel();
        let waiter = {
            let scheduler = Arc::clone(&scheduler);
            std::thread::spawn(move || {
                let started = Instant::now();
                let result = scheduler
                    .wait_event(event, Duration::from_secs(5), true)
                    .expect("wait");
                sender.send((result, started.elapsed())).unwrap();
            })
        };
        std::thread::sleep(Duration::from_millis(30));
        scheduler.set_event(event).expect("set");
        let (result, elapsed) = receiver
            .recv_timeout(Duration::from_secs(2))
            .expect("woken");
        assert_eq!(result, WaitResult::Acquired);
        assert!(elapsed < Duration::from_secs(2));
        waiter.join().expect("waiter");
        // The auto-reset event is clear again.
        assert_eq!(
            scheduler
                .wait_event(event, Duration::from_millis(10), true)
                .unwrap(),
            WaitResult::TimedOut
        );
    }

    #[test]
    fn a_semaphore_limits_concurrent_holders() {
        let scheduler = Scheduler::new(space());
        let semaphore = scheduler.create_semaphore(1, 1).expect("semaphore");
        assert_eq!(
            scheduler
                .acquire(semaphore, 1, Duration::from_millis(5))
                .unwrap(),
            WaitResult::Acquired
        );
        assert_eq!(
            scheduler
                .acquire(semaphore, 2, Duration::from_millis(5))
                .unwrap(),
            WaitResult::TimedOut
        );
        scheduler.release(semaphore, 1).expect("release");
        assert!(scheduler.release(semaphore, 1).is_err(), "at its maximum");
        assert!(scheduler.create_semaphore(2, 1).is_err());
    }

    #[test]
    fn a_failing_thread_is_reported_as_failed() {
        let shared = space();
        // An empty page executes zero bytes, which the interpreter refuses.
        shared
            .with(|space| {
                space
                    .map(
                        BASE + 0x4000,
                        0x1000,
                        Protection::ReadExecute,
                        RegionKind::Image,
                        "bad",
                        None,
                    )
                    .expect("bad page");
            })
            .unwrap();
        let scheduler = Scheduler::new(shared);
        let id = scheduler
            .spawn(ThreadSpec::new("bad", BASE + 0x4000), None)
            .expect("spawn");
        let status = scheduler.join(id).expect("join");
        assert_eq!(status.state, ThreadState::Failed);
        assert!(status.failure.is_some());
    }
}
