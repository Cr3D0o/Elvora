//! GPU synchronisation state, fence lifecycle, dependency tracking and
//! failure recovery.
//!
//! The tracker is a bounded, thread-safe bookkeeping layer. It does not wait
//! on the GPU itself: the host waits on D3D12 fences and reports their
//! progress here. One lock guards the small state model, so the normal path
//! costs a few map lookups per submission and one per fence signal; no
//! command-list data or resource payload is stored.
//!
//! Fence failures are represented separately from completed values. A failed
//! submission can fail a fence for an expected value without moving the
//! completed value forward, so a waiter can never mistake failure for
//! successful completion.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

pub type SubmissionId = u64;
pub type QueueId = u64;
pub type ResourceId = u64;

/// Maximum length of a crash snapshot. The failure path must not allocate an
/// unbounded report while the GPU or process state is already damaged.
pub const SNAPSHOT_MAX: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FenceKey(pub usize);

static NEXT_FENCE_KEY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);

/// Allocate a fence identity that is never reused after the fence object is
/// released, so a recycled address cannot inherit stale completion state.
pub fn new_fence_key() -> FenceKey {
    FenceKey(NEXT_FENCE_KEY.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueKind {
    Direct,
    Compute,
    Copy,
    Bundle,
    Other,
}

impl QueueKind {
    pub fn name(self) -> &'static str {
        match self {
            QueueKind::Direct => "direct",
            QueueKind::Compute => "compute",
            QueueKind::Copy => "copy",
            QueueKind::Bundle => "bundle",
            QueueKind::Other => "other",
        }
    }

    /// Map a D3D12 command-list type to our queue kind.
    pub fn from_d3d12_kind(kind: u32) -> QueueKind {
        match kind {
            0 => QueueKind::Direct,
            1 => QueueKind::Bundle,
            2 => QueueKind::Compute,
            3 => QueueKind::Copy,
            _ => QueueKind::Other,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SubmissionState {
    Created,
    Recorded,
    Queued,
    Submitted,
    Executing,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
}

impl SubmissionState {
    pub fn name(self) -> &'static str {
        match self {
            SubmissionState::Created => "CREATED",
            SubmissionState::Recorded => "RECORDED",
            SubmissionState::Queued => "QUEUED",
            SubmissionState::Submitted => "SUBMITTED",
            SubmissionState::Executing => "EXECUTING",
            SubmissionState::Completed => "COMPLETED",
            SubmissionState::Failed => "FAILED",
            SubmissionState::Cancelled => "CANCELLED",
            SubmissionState::TimedOut => "TIMED_OUT",
        }
    }

    pub fn terminal(self) -> bool {
        matches!(
            self,
            SubmissionState::Completed
                | SubmissionState::Failed
                | SubmissionState::Cancelled
                | SubmissionState::TimedOut
        )
    }

    fn allowed(from: SubmissionState, to: SubmissionState) -> bool {
        use SubmissionState::*;
        match from {
            Created => matches!(to, Recorded | Cancelled | Failed | TimedOut),
            Recorded => matches!(to, Queued | Cancelled | Failed | TimedOut),
            Queued => matches!(to, Submitted | Cancelled | Failed | TimedOut),
            Submitted => matches!(to, Executing | Completed | Failed | TimedOut),
            Executing => matches!(to, Completed | Failed | TimedOut | Cancelled),
            Completed | Failed | Cancelled | TimedOut => false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TransitionError {
    UnknownSubmission(SubmissionId),
    InvalidTransition {
        submission: SubmissionId,
        from: SubmissionState,
        to: SubmissionState,
    },
    DependenciesPending(Vec<SubmissionId>),
    DeviceLost(String),
    QueueStalled(QueueId),
}

impl std::fmt::Display for TransitionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TransitionError::UnknownSubmission(id) => write!(f, "submission {id} is not live"),
            TransitionError::InvalidTransition {
                submission,
                from,
                to,
            } => {
                write!(
                    f,
                    "submission {submission}: {} -> {} is invalid",
                    from.name(),
                    to.name()
                )
            }
            TransitionError::DependenciesPending(deps) => {
                write!(f, "dependencies pending: {deps:?}")
            }
            TransitionError::DeviceLost(reason) => write!(f, "device is lost: {reason}"),
            TransitionError::QueueStalled(queue) => write!(f, "queue {queue} is stalled"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FailureKind {
    Submission,
    DependencyFailed,
    QueueStalled,
    DeviceLost,
    Cancelled,
}

impl FailureKind {
    pub fn name(self) -> &'static str {
        match self {
            FailureKind::Submission => "submission",
            FailureKind::DependencyFailed => "dependency_failed",
            FailureKind::QueueStalled => "queue_stalled",
            FailureKind::DeviceLost => "device_lost",
            FailureKind::Cancelled => "cancelled",
        }
    }
}

/// Error details from the backend. D3D12/D3DMetal does not expose Metal
/// command-buffer status or NSError fields directly, so those fields are
/// optional and are filled only where a diagnostic layer provides them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MetalErrorInfo {
    pub command_buffer_status: Option<String>,
    pub completion_status: Option<String>,
    pub domain: Option<String>,
    pub code: Option<i64>,
    pub description: Option<String>,
}

impl MetalErrorInfo {
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = &self.command_buffer_status {
            parts.push(format!("command_buffer={v}"));
        }
        if let Some(v) = &self.completion_status {
            parts.push(format!("completion={v}"));
        }
        if let Some(v) = &self.domain {
            parts.push(format!("domain={v}"));
        }
        if let Some(v) = self.code {
            parts.push(format!("code={v}"));
        }
        if let Some(v) = &self.description {
            parts.push(format!("description={v}"));
        }
        if parts.is_empty() {
            "none".to_owned()
        } else {
            parts.join(", ")
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    pub metal: Option<MetalErrorInfo>,
}

impl Failure {
    pub fn submission(message: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Submission,
            message: message.into(),
            metal: None,
        }
    }

    pub fn submission_with_metal(message: impl Into<String>, metal: MetalErrorInfo) -> Self {
        Self {
            kind: FailureKind::Submission,
            message: message.into(),
            metal: Some(metal),
        }
    }

    pub fn dependency_failed(dependency: SubmissionId, cause: &Failure) -> Self {
        Self {
            kind: FailureKind::DependencyFailed,
            message: format!(
                "dependency submission {dependency} failed: {}",
                cause.message
            ),
            metal: None,
        }
    }

    pub fn queue_stalled(queue: QueueId, reason: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::QueueStalled,
            message: format!("queue {queue} stalled: {}", reason.into()),
            metal: None,
        }
    }

    pub fn device_lost(reason: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::DeviceLost,
            message: reason.into(),
            metal: None,
        }
    }

    pub fn cancelled(reason: impl Into<String>) -> Self {
        Self {
            kind: FailureKind::Cancelled,
            message: reason.into(),
            metal: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Completed,
    Failed(Failure),
    Cancelled(String),
    TimedOut(String),
}

impl Outcome {
    pub fn name(&self) -> &'static str {
        match self {
            Outcome::Completed => "COMPLETED",
            Outcome::Failed(_) => "FAILED",
            Outcome::Cancelled(_) => "CANCELLED",
            Outcome::TimedOut(_) => "TIMED_OUT",
        }
    }

    pub fn failure(&self) -> Option<&Failure> {
        match self {
            Outcome::Failed(f) => Some(f),
            Outcome::TimedOut(_) => None,
            Outcome::Completed | Outcome::Cancelled(_) => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecoveryLevel {
    Submission,
    Queue,
    Device,
    Runtime,
}

impl RecoveryLevel {
    pub fn name(self) -> &'static str {
        match self {
            RecoveryLevel::Submission => "L1-submission",
            RecoveryLevel::Queue => "L2-queue",
            RecoveryLevel::Device => "L3-device",
            RecoveryLevel::Runtime => "L4-runtime",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecoveryRecord {
    pub level: RecoveryLevel,
    pub action: String,
    pub outcome: String,
    pub at_ms: u64,
    pub submission: Option<SubmissionId>,
    pub queue: Option<QueueId>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateError {
    MissingProducer {
        dependency: SubmissionId,
        queue: QueueId,
    },
    DependencyCycle(Vec<SubmissionId>),
    DeviceLost(String),
    QueueStalled(QueueId),
}

impl std::fmt::Display for CreateError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CreateError::MissingProducer { dependency, queue } => {
                write!(
                    f,
                    "submission on queue {queue} waits for missing producer {dependency}"
                )
            }
            CreateError::DependencyCycle(path) => write!(f, "dependency cycle rejected: {path:?}"),
            CreateError::DeviceLost(reason) => write!(f, "device is lost: {reason}"),
            CreateError::QueueStalled(queue) => write!(f, "queue {queue} is stalled"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalOutcome {
    Advanced { previous: u64, value: u64 },
    Duplicate { value: u64 },
    Stale { current: u64, attempted: u64 },
    Rejected { reason: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitOutcome {
    Reached(u64),
    Pending,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WaitBlocking {
    Reached(u64),
    Failed(String),
    TimedOut { current: u64, expected: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EventKind {
    SubmissionSlow,
    SubmissionTimedOut,
    FenceStale,
    FenceDuplicate,
    FenceFailed,
    DependencyCycle,
    MissingProducer,
    QueueStalled,
    DependencyFailed,
    DeviceLost,
    InvalidTransition,
    Recovery,
    ResourceBlocked,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Severity {
    Info,
    Warn,
    Error,
}

impl Severity {
    pub fn name(self) -> &'static str {
        match self {
            Severity::Info => "INFO",
            Severity::Warn => "WARN",
            Severity::Error => "ERROR",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub at_ms: u64,
    pub severity: Severity,
    pub kind: EventKind,
    pub message: String,
    pub submission: Option<SubmissionId>,
    pub queue: Option<QueueId>,
    pub fence: Option<FenceKey>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    UnsignaledFence {
        fence: FenceKey,
        expected: u64,
        observed: u64,
        waiters: usize,
        oldest_wait_ms: u64,
    },
    DuplicateFenceSignal {
        fence: FenceKey,
        count: u64,
    },
    StaleFenceSignal {
        fence: FenceKey,
        current: u64,
        attempted: u64,
    },
    MissingProducer {
        submission: Option<SubmissionId>,
        dependency: SubmissionId,
    },
    DependencyCycle {
        path: Vec<SubmissionId>,
    },
    StalledQueue {
        queue: QueueId,
        blocked_submission: Option<SubmissionId>,
        wait_ms: u64,
    },
    WaitingOnFailedDependency {
        submission: SubmissionId,
        dependency: SubmissionId,
    },
    FenceFailed {
        fence: FenceKey,
        reason: String,
    },
    SlowSubmission {
        submission: SubmissionId,
        age_ms: u64,
        wait_ms: u64,
    },
    TimedOutSubmission {
        submission: SubmissionId,
        age_ms: u64,
        wait_ms: u64,
    },
}

#[derive(Clone, Debug)]
pub struct SubmissionInfo {
    pub id: SubmissionId,
    pub queue: QueueId,
    pub queue_kind: QueueKind,
    pub state: SubmissionState,
    pub deps: Vec<SubmissionId>,
    pub dependents: Vec<SubmissionId>,
    pub unsatisfied: Vec<SubmissionId>,
    pub resources: Vec<ResourceId>,
    pub created_ms: u64,
    pub updated_ms: u64,
    pub submitted_ms: Option<u64>,
    pub executing_ms: Option<u64>,
    pub age_ms: u64,
    pub wait_ms: u64,
    pub fence: Option<(FenceKey, u64)>,
    pub failure: Option<Failure>,
    pub outcome: Option<Outcome>,
    pub recovery: Option<RecoveryRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResourceState {
    Allocated,
    Recorded,
    Queued,
    WaitingDependency,
    Executing,
    SafeToReclaim,
    Abandoned,
    Reclaimed,
}

impl ResourceState {
    pub fn name(&self) -> &'static str {
        match self {
            ResourceState::Allocated => "Allocated",
            ResourceState::Recorded => "Recorded",
            ResourceState::Queued => "Queued",
            ResourceState::WaitingDependency => "WaitingDependency",
            ResourceState::Executing => "Executing",
            ResourceState::SafeToReclaim => "SafeToReclaim",
            ResourceState::Abandoned => "Abandoned",
            ResourceState::Reclaimed => "Reclaimed",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReclaimError {
    UnknownResource(ResourceId),
    StillReferenced(SubmissionId),
    UnconfirmedOwnership,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecoveryReport {
    pub failed: Vec<SubmissionId>,
    pub failed_fences: Vec<FenceKey>,
    pub stalled_queues: Vec<QueueId>,
    pub resources_pinned: usize,
    pub resources_released: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TimeoutReport {
    pub slow: Vec<SubmissionId>,
    pub timed_out: Vec<SubmissionId>,
    pub failed_dependents: Vec<SubmissionId>,
    pub stalled_queues: Vec<QueueId>,
    pub failed_fences: Vec<FenceKey>,
}

#[derive(Clone, Copy, Debug)]
pub struct SyncConfig {
    /// Emit one slow-warning when a submission or wait passes this age.
    pub soft_timeout_ms: u64,
    /// Mark a submission TIMED_OUT and propagate when a wait has no progress
    /// for this long. Production waits still check device health.
    pub hard_timeout_ms: u64,
    /// Blocking waits use event waits or condvars, never a tight spin.
    pub poll_ms: u64,
    pub history_limit: usize,
    pub failed_limit: usize,
    pub event_limit: usize,
    pub throttle_ms: u64,
    pub max_events_per_key: u32,
}

impl Default for SyncConfig {
    fn default() -> Self {
        Self {
            soft_timeout_ms: 10_000,
            hard_timeout_ms: 60_000,
            poll_ms: 50,
            history_limit: 64,
            failed_limit: 16,
            event_limit: 128,
            throttle_ms: 1_000,
            max_events_per_key: 8,
        }
    }
}

impl SyncConfig {
    /// Read `VICTORY_SYNC_TIMEOUT_MS` (soft) and
    /// `VICTORY_SYNC_HARD_TIMEOUT_MS` (hard). Values are clamped to at least
    /// 1 ms and the hard timeout is never shorter than the soft one.
    pub fn from_env() -> Self {
        let soft = env_ms("VICTORY_SYNC_TIMEOUT_MS").unwrap_or(10_000).max(1);
        let hard = env_ms("VICTORY_SYNC_HARD_TIMEOUT_MS")
            .unwrap_or(60_000)
            .max(soft);
        Self {
            soft_timeout_ms: soft,
            hard_timeout_ms: hard,
            ..Self::default()
        }
    }
}

fn env_ms(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()?
        .parse::<u64>()
        .ok()
        .filter(|v| *v > 0)
}

struct QueueRecord {
    kind: QueueKind,
    stalled: bool,
    last_submission: Option<SubmissionId>,
}

#[derive(Clone)]
struct FenceWaiter {
    expected: u64,
    queue: Option<QueueId>,
    submission: Option<SubmissionId>,
    since_ms: u64,
}

#[derive(Default)]
struct FenceRecord {
    completed: u64,
    failed: Option<Failure>,
    waiters: Vec<FenceWaiter>,
    producers: BTreeMap<u64, SubmissionId>,
    producer_queues: BTreeMap<u64, QueueId>,
    signals: u64,
    duplicates: u64,
    stale: u64,
    last_stale_attempt: Option<u64>,
    last_signal_ms: Option<u64>,
}

struct ResourceRecord {
    state: ResourceState,
    holders: BTreeSet<SubmissionId>,
    abandoned: bool,
}

#[derive(Clone)]
struct SubmissionRecord {
    id: SubmissionId,
    queue: QueueId,
    queue_kind: QueueKind,
    state: SubmissionState,
    deps: Vec<SubmissionId>,
    dependents: BTreeSet<SubmissionId>,
    unsatisfied: BTreeSet<SubmissionId>,
    resources: Vec<ResourceId>,
    created_ms: u64,
    updated_ms: u64,
    submitted_ms: Option<u64>,
    executing_ms: Option<u64>,
    dep_wait_since_ms: Option<u64>,
    gpu_wait_since_ms: Option<u64>,
    fence: Option<(FenceKey, u64)>,
    failure: Option<Failure>,
    outcome: Option<Outcome>,
    recovery: Option<RecoveryRecord>,
}

#[derive(Clone)]
enum DeviceState {
    Alive,
    Lost(Failure),
}

struct Inner {
    now_ms: u64,
    next_submission: SubmissionId,
    next_queue: QueueId,
    device: DeviceState,
    queues: BTreeMap<QueueId, QueueRecord>,
    live: HashMap<SubmissionId, SubmissionRecord>,
    recent: VecDeque<SubmissionInfo>,
    failed: VecDeque<SubmissionInfo>,
    terminal: VecDeque<(SubmissionId, Outcome)>,
    fences: HashMap<FenceKey, FenceRecord>,
    resources: BTreeMap<ResourceId, ResourceRecord>,
    events: VecDeque<Event>,
    throttle: HashMap<(EventKind, u64), (u32, u64)>,
    cycles: VecDeque<Vec<SubmissionId>>,
    missing: VecDeque<(Option<SubmissionId>, SubmissionId)>,
    recoveries: VecDeque<RecoveryRecord>,
    last_completed: Option<SubmissionInfo>,
    last_submitted: Option<SubmissionInfo>,
    last_failed: Option<SubmissionInfo>,
    history_limit: usize,
    failed_limit: usize,
    event_limit: usize,
    throttle_ms: u64,
    max_events_per_key: u32,
    logs_suppressed: u64,
    stats: Stats,
}

#[derive(Default)]
struct Stats {
    submissions_created: u64,
    submissions_completed: u64,
    submissions_failed: u64,
    submissions_timed_out: u64,
    fence_signals: u64,
    fence_duplicates: u64,
    fence_stale: u64,
    fence_failures: u64,
    resources_reclaimed: u64,
}

/// Thread-safe bounded sync tracker. All public methods take `&self`; the one
/// internal mutex is never held while calling into the host or logging.
pub struct Tracker {
    inner: Mutex<Inner>,
    moved: Condvar,
}

impl Tracker {
    pub fn new(now_ms: u64) -> Self {
        Self::with_config(now_ms, SyncConfig::default())
    }

    pub fn with_config(now_ms: u64, config: SyncConfig) -> Self {
        Self {
            inner: Mutex::new(Inner {
                now_ms,
                next_submission: 0,
                next_queue: 0,
                device: DeviceState::Alive,
                queues: BTreeMap::new(),
                live: HashMap::new(),
                recent: VecDeque::new(),
                failed: VecDeque::new(),
                terminal: VecDeque::new(),
                fences: HashMap::new(),
                resources: BTreeMap::new(),
                events: VecDeque::new(),
                throttle: HashMap::new(),
                cycles: VecDeque::new(),
                missing: VecDeque::new(),
                recoveries: VecDeque::new(),
                last_completed: None,
                last_submitted: None,
                last_failed: None,
                history_limit: config.history_limit.max(1),
                failed_limit: config.failed_limit.max(1),
                event_limit: config.event_limit.max(1),
                throttle_ms: config.throttle_ms,
                max_events_per_key: config.max_events_per_key.max(1),
                logs_suppressed: 0,
                stats: Stats::default(),
            }),
            moved: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Advance the tracker's monotonic clock. Time never moves backwards.
    pub fn advance(&self, now_ms: u64) -> u64 {
        let mut inner = self.lock();
        inner.now_ms = inner.now_ms.max(now_ms);
        inner.now_ms
    }

    pub fn register_queue(&self, kind: QueueKind) -> QueueId {
        let mut inner = self.lock();
        inner.next_queue += 1;
        let id = inner.next_queue;
        inner.queues.insert(
            id,
            QueueRecord {
                kind,
                stalled: false,
                last_submission: None,
            },
        );
        id
    }

    pub fn queue_stalled(&self, queue: QueueId) -> bool {
        self.lock().queues.get(&queue).is_some_and(|q| q.stalled)
    }

    pub fn device_lost_reason(&self) -> Option<String> {
        match &self.lock().device {
            DeviceState::Alive => None,
            DeviceState::Lost(f) => Some(f.message.clone()),
        }
    }

    pub fn create(
        &self,
        queue: QueueId,
        deps: &[SubmissionId],
        resources: &[ResourceId],
    ) -> Result<SubmissionId, CreateError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let result = inner.create(queue, deps, resources, now);
        if result.is_ok() {
            inner.prune_tables();
        }
        result
    }

    /// Add a dependency to a live consumer. Checks missing producers and
    /// cycles before changing the graph; a failed dependency fails the
    /// consumer through normal propagation.
    pub fn add_dependency(
        &self,
        submission: SubmissionId,
        dependency: SubmissionId,
    ) -> Result<(), CreateError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        if !inner.live.contains_key(&submission) {
            return Err(CreateError::MissingProducer {
                dependency: submission,
                queue: 0,
            });
        }
        if let Err(e) = inner.validate_dependency(submission, dependency) {
            match &e {
                CreateError::MissingProducer { dependency: d, .. } => {
                    inner.missing.push_back((Some(submission), *d));
                    while inner.missing.len() > 32 {
                        inner.missing.pop_front();
                    }
                    inner.note(
                        now,
                        Severity::Warn,
                        EventKind::MissingProducer,
                        format!("submission {submission} waits for missing producer {dependency}"),
                        Some(submission),
                        None,
                        None,
                    );
                }
                CreateError::DependencyCycle(path) => {
                    inner.cycles.push_back(path.clone());
                    while inner.cycles.len() > 16 {
                        inner.cycles.pop_front();
                    }
                    inner.note(
                        now,
                        Severity::Error,
                        EventKind::DependencyCycle,
                        format!("dependency cycle rejected: {path:?}"),
                        Some(submission),
                        None,
                        None,
                    );
                }
                _ => {}
            }
            return Err(e);
        }
        inner.add_dependency(submission, dependency, now);
        Ok(())
    }

    pub fn transition(&self, id: SubmissionId, to: SubmissionState) -> Result<(), TransitionError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        inner.transition(id, to, now)
    }

    pub fn submit_with_fence(
        &self,
        id: SubmissionId,
        fence: FenceKey,
        expected: u64,
    ) -> Result<(), TransitionError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        inner.transition(id, SubmissionState::Submitted, now)?;
        if let Some(rec) = inner.live.get_mut(&id) {
            rec.fence = Some((fence, expected));
        }
        let queue = inner.live.get(&id).map(|rec| rec.queue);
        let fence_rec = inner.fences.entry(fence).or_default();
        remember_producer(fence_rec, expected, id);
        if let Some(queue) = queue {
            remember_producer_queue(fence_rec, expected, queue);
        }
        Ok(())
    }

    pub fn bind_fence(&self, id: SubmissionId, fence: FenceKey, expected: u64) {
        let mut inner = self.lock();
        let queue = inner.live.get(&id).map(|rec| rec.queue);
        if let Some(rec) = inner.live.get_mut(&id) {
            rec.fence = Some((fence, expected));
        }
        let fence_rec = inner.fences.entry(fence).or_default();
        remember_producer(fence_rec, expected, id);
        if let Some(queue) = queue {
            remember_producer_queue(fence_rec, expected, queue);
        }
    }

    pub fn complete(&self, id: SubmissionId) -> Result<(), TransitionError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        inner.transition(id, SubmissionState::Completed, now)
    }

    pub fn note_progress(&self, id: SubmissionId) -> Result<(), TransitionError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let Some(rec) = inner.live.get_mut(&id) else {
            return Err(TransitionError::UnknownSubmission(id));
        };
        if rec.state.terminal() {
            return Ok(());
        }
        rec.updated_ms = now;
        if rec.submitted_ms.is_some() {
            rec.gpu_wait_since_ms = Some(now);
        }
        Ok(())
    }

    pub fn fail(&self, id: SubmissionId, failure: Failure) -> RecoveryReport {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        inner.fail_recursive(id, failure, now, &mut report);
        inner.note(
            now,
            Severity::Error,
            EventKind::Failed,
            format!(
                "submission {id} failed; failed {}/fences {}/stalled queues {}",
                report.failed.len(),
                report.failed_fences.len(),
                report.stalled_queues.len()
            ),
            Some(id),
            None,
            None,
        );
        drop(inner);
        self.moved.notify_all();
        report
    }

    pub fn cancel(&self, id: SubmissionId, reason: impl Into<String>) -> RecoveryReport {
        let reason = reason.into();
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        inner.cancel_recursive(id, reason, now, &mut report);
        drop(inner);
        self.moved.notify_all();
        report
    }

    /// Level 2: stop a stalled queue, fail its live work and propagate to
    /// dependents. The queue is marked stalled and rejects new work until an
    /// explicit resume; the runtime never calls resume speculatively.
    pub fn recover_queue(&self, queue: QueueId, reason: impl Into<String>) -> RecoveryReport {
        let reason = reason.into();
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        inner.stall_queue(queue, reason, now, &mut report);
        drop(inner);
        self.moved.notify_all();
        report
    }

    pub fn resume_queue(&self, queue: QueueId) -> bool {
        let mut inner = self.lock();
        if matches!(inner.device, DeviceState::Lost(_)) {
            return false;
        }
        let empty = !inner.live.values().any(|s| s.queue == queue);
        if empty && let Some(q) = inner.queues.get_mut(&queue) {
            q.stalled = false;
            return true;
        }
        false
    }

    /// Level 3: mark the device unavailable, fail all pending work, resolve
    /// CPU waiters with failure, and permit resource release only after this
    /// confirmed termination. There is no reset or re-creation here.
    pub fn device_lost(&self, reason: impl Into<String>) -> RecoveryReport {
        let reason = reason.into();
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        inner.device_lost(reason, now, &mut report);
        drop(inner);
        self.moved.notify_all();
        report
    }

    pub fn shutdown(&self, reason: impl Into<String>) -> RecoveryReport {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        let failure = Failure::device_lost(reason.into());
        let ids: Vec<SubmissionId> = inner.live.keys().copied().collect();
        for q in inner.queues.values_mut() {
            q.stalled = true;
        }
        for id in ids {
            inner.fail_recursive(id, failure.clone(), now, &mut report);
        }
        for fence in inner.fences.values_mut() {
            if fence.failed.is_none() {
                fence.failed = Some(failure.clone());
            }
            fence.waiters.clear();
        }
        inner.release_all_resources();
        inner.record_recovery(
            RecoveryLevel::Runtime,
            "runtime shutdown: cancel/fail all pending GPU work",
            format!(
                "resolved {} submissions, {} fences",
                report.failed.len(),
                report.failed_fences.len()
            ),
            now,
            None,
            None,
        );
        drop(inner);
        self.moved.notify_all();
        report
    }

    pub fn fence_signal(
        &self,
        fence: FenceKey,
        value: u64,
        producer: Option<SubmissionId>,
        producer_queue: Option<QueueId>,
    ) -> SignalOutcome {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let result = inner.fence_signal(fence, value, producer, producer_queue, now);
        inner.prune_tables();
        drop(inner);
        self.moved.notify_all();
        result
    }

    /// Drop a released fence object's record; unique keys are never reused.
    pub fn forget_fence(&self, fence: FenceKey) {
        let mut inner = self.lock();
        if inner
            .fences
            .get(&fence)
            .is_some_and(|r| r.waiters.is_empty())
        {
            inner.fences.remove(&fence);
        }
    }

    pub fn fence_wait(
        &self,
        fence: FenceKey,
        expected: u64,
        queue: Option<QueueId>,
        consumer: Option<SubmissionId>,
    ) -> WaitOutcome {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let result = inner.fence_wait(fence, expected, queue, consumer, now);
        drop(inner);
        self.moved.notify_all();
        result
    }

    pub fn fence_fail(&self, fence: FenceKey, failure: Failure) -> RecoveryReport {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = RecoveryReport::default();
        inner.fail_fence(fence, failure, now, &mut report);
        drop(inner);
        self.moved.notify_all();
        report
    }

    /// Record who will signal a fence value without advancing the completed
    /// value. Queue `Signal` calls use this so cross-queue waiters can name
    /// the producer queue before the work has actually completed.
    pub fn fence_producer(
        &self,
        fence: FenceKey,
        queue: QueueId,
        value: u64,
        producer: Option<SubmissionId>,
    ) {
        let mut inner = self.lock();
        let rec = inner.fences.entry(fence).or_default();
        remember_producer_queue(rec, value, queue);
        if let Some(p) = producer {
            remember_producer(rec, value, p);
        }
    }

    /// Block on a fence without spinning. Uses the tracker's condvar and a
    /// caller-provided bound; returns explicit failure when the fence failed.
    pub fn wait_for_fence(&self, fence: FenceKey, expected: u64, timeout_ms: u64) -> WaitBlocking {
        if expected == 0 {
            return WaitBlocking::Reached(self.fence_completed(fence));
        }
        let deadline = Instant::now() + std::time::Duration::from_millis(timeout_ms);
        let mut inner = self.lock();
        loop {
            let Some(record) = inner.fences.get(&fence) else {
                if Instant::now() >= deadline {
                    return WaitBlocking::TimedOut {
                        current: 0,
                        expected,
                    };
                }
                let left = deadline.saturating_duration_since(Instant::now());
                inner = self
                    .moved
                    .wait_timeout(inner, left.min(std::time::Duration::from_millis(250)))
                    .unwrap_or_else(|e| e.into_inner())
                    .0;
                continue;
            };
            if let Some(f) = &record.failed {
                return WaitBlocking::Failed(f.message.clone());
            }
            if record.completed >= expected {
                return WaitBlocking::Reached(record.completed);
            }
            let now = Instant::now();
            if now >= deadline {
                return WaitBlocking::TimedOut {
                    current: record.completed,
                    expected,
                };
            }
            let left = deadline.saturating_duration_since(now);
            let step = left.min(std::time::Duration::from_millis(250));
            inner = self
                .moved
                .wait_timeout(inner, step)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Check ages and waits against the configured thresholds. A soft limit
    /// only records a throttled slow diagnostic. A hard limit marks the
    /// submission TIMED_OUT, stalls its queue, and propagates to dependents.
    pub fn evaluate_timeouts(&self, config: &SyncConfig) -> TimeoutReport {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let mut report = TimeoutReport::default();
        let ids: Vec<SubmissionId> = inner.live.keys().copied().collect();
        for id in ids {
            let Some(rec) = inner.live.get(&id) else {
                continue;
            };
            let (age, wait) = submission_age_wait(rec, now);
            // Execution-only work (submitted/executing with no dependency or
            // fence wait) is never force-failed by a timeout: a long-running
            // legitimate workload only produces a soft warning. Waits on a
            // dependency, a fence, or a queued submission are hard-eligible.
            let executing = matches!(
                rec.state,
                SubmissionState::Submitted | SubmissionState::Executing
            );
            let dep_wait = rec.dep_wait_since_ms.map(|t| now.saturating_sub(t));
            let gpu_wait = if executing {
                rec.gpu_wait_since_ms
                    .or(rec.submitted_ms)
                    .map(|t| now.saturating_sub(t))
                    .unwrap_or(0)
            } else {
                0
            };
            let (metric, hard_eligible) = if executing {
                match dep_wait {
                    Some(d) => (d.max(wait), true),
                    None => (gpu_wait, false),
                }
            } else {
                (age.max(wait), true)
            };
            let soft = config.soft_timeout_ms.max(1);
            let hard = config.hard_timeout_ms.max(1);
            if hard_eligible && metric >= hard {
                report.timed_out.push(id);
            } else if metric >= soft {
                report.slow.push(id);
                let queue = rec.queue;
                let fence = rec.fence.map(|f| f.0);
                inner.note(
                    now,
                    Severity::Warn,
                    EventKind::SubmissionSlow,
                    format!("submission {id} slow: age {age} ms, wait {wait} ms (soft {soft} ms, hard {hard} ms, hard_eligible {hard_eligible})"),
                    Some(id),
                    Some(queue),
                    fence,
                );
            }
        }
        for id in report.timed_out.clone() {
            let Some(rec) = inner.live.get(&id).cloned() else {
                continue;
            };
            let (age, wait) = submission_age_wait(&rec, now);
            let reason = format!(
                "timed out after age {age} ms, wait {wait} ms (hard {} ms)",
                config.hard_timeout_ms
            );
            let queue = rec.queue;
            let mut rr = RecoveryReport::default();
            inner.fail_recursive_as(
                id,
                Failure::queue_stalled(queue, reason.clone()),
                SubmissionState::TimedOut,
                now,
                &mut rr,
            );
            inner.stall_queue(queue, reason, now, &mut rr);
            for failed in rr.failed {
                if !report.failed_dependents.contains(&failed) {
                    report.failed_dependents.push(failed);
                }
            }
            for stalled in rr.stalled_queues {
                if !report.stalled_queues.contains(&stalled) {
                    report.stalled_queues.push(stalled);
                }
            }
            for failed in rr.failed_fences {
                if !report.failed_fences.contains(&failed) {
                    report.failed_fences.push(failed);
                }
            }
        }
        // Title queue waits register on fence waiters without a submission of
        // their own. A waiter on a live fence that passes the hard threshold
        // is a stalled queue: fail the fence (never mark it completed) and
        // propagate to that queue's waiting work.
        let hard = config.hard_timeout_ms.max(1);
        let mut timed_out_fences: Vec<(FenceKey, QueueId, u64, u64)> = Vec::new();
        for (&fence, rec) in &inner.fences {
            if rec.failed.is_some() {
                continue;
            }
            let mut worst: Option<(QueueId, u64, u64)> = None;
            for w in &rec.waiters {
                if w.expected > rec.completed
                    && let Some(queue) = w.queue
                {
                    let waited = now.saturating_sub(w.since_ms);
                    if waited >= hard && worst.is_none_or(|(_, _, previous)| waited > previous) {
                        worst = Some((queue, waited, w.expected));
                    }
                }
            }
            if let Some((queue, waited, expected)) = worst {
                timed_out_fences.push((fence, queue, waited, expected));
            }
        }
        for (fence, queue, waited, expected) in timed_out_fences {
            let reason = format!(
                "queue {queue} waited {waited} ms on fence {:#x}@{expected} (hard {hard} ms)",
                fence.0
            );
            let mut rr = RecoveryReport::default();
            inner.fail_fence(fence, Failure::queue_stalled(queue, reason), now, &mut rr);
            report.failed_fences.push(fence);
            for failed in rr.failed {
                if !report.failed_dependents.contains(&failed) {
                    report.failed_dependents.push(failed);
                }
            }
            for stalled in rr.stalled_queues {
                if !report.stalled_queues.contains(&stalled) {
                    report.stalled_queues.push(stalled);
                }
            }
        }
        drop(inner);
        self.moved.notify_all();
        report
    }

    pub fn diagnose(&self, config: &SyncConfig) -> Vec<Finding> {
        let inner = self.lock();
        let now = inner.now_ms;
        let mut out = Vec::new();
        for (&fence, rec) in &inner.fences {
            if let Some(failure) = &rec.failed {
                out.push(Finding::FenceFailed {
                    fence,
                    reason: failure.message.clone(),
                });
            }
            for w in &rec.waiters {
                if rec.completed < w.expected {
                    let oldest = rec
                        .waiters
                        .iter()
                        .map(|w| now.saturating_sub(w.since_ms))
                        .max()
                        .unwrap_or(0);
                    out.push(Finding::UnsignaledFence {
                        fence,
                        expected: w.expected,
                        observed: rec.completed,
                        waiters: rec.waiters.len(),
                        oldest_wait_ms: oldest,
                    });
                    break;
                }
            }
            if rec.duplicates > 0 {
                out.push(Finding::DuplicateFenceSignal {
                    fence,
                    count: rec.duplicates,
                });
            }
            if rec.stale > 0 {
                out.push(Finding::StaleFenceSignal {
                    fence,
                    current: rec.completed,
                    attempted: rec.last_stale_attempt.unwrap_or(rec.completed),
                });
            }
        }
        for (submission, dependency) in &inner.missing {
            out.push(Finding::MissingProducer {
                submission: *submission,
                dependency: *dependency,
            });
        }
        for path in &inner.cycles {
            out.push(Finding::DependencyCycle { path: path.clone() });
        }
        for (&queue, rec) in &inner.queues {
            let blocked: Vec<&SubmissionRecord> =
                inner.live.values().filter(|s| s.queue == queue).collect();
            let max_wait = blocked
                .iter()
                .map(|s| {
                    submission_age_wait(s, now).1.max(
                        if !s.state.terminal()
                            && !matches!(
                                s.state,
                                SubmissionState::Submitted | SubmissionState::Executing
                            )
                        {
                            submission_age_wait(s, now).0
                        } else {
                            0
                        },
                    )
                })
                .max()
                .unwrap_or(0);
            let blocked_by_failure = blocked.iter().find(|s| {
                s.failure.is_some()
                    || s.deps
                        .iter()
                        .any(|d| inner.failed.iter().any(|f| f.id == *d))
            });
            if rec.stalled
                || max_wait >= config.soft_timeout_ms.max(1)
                || blocked_by_failure.is_some()
            {
                out.push(Finding::StalledQueue {
                    queue,
                    blocked_submission: blocked_by_failure
                        .map(|s| s.id)
                        .or_else(|| blocked.first().map(|s| s.id)),
                    wait_ms: max_wait,
                });
            }
        }
        for rec in inner.live.values() {
            for d in &rec.unsatisfied {
                if inner.failed.iter().any(|f| f.id == *d) {
                    out.push(Finding::WaitingOnFailedDependency {
                        submission: rec.id,
                        dependency: *d,
                    });
                }
            }
            let (age, wait) = submission_age_wait(rec, now);
            if matches!(
                rec.state,
                SubmissionState::Failed | SubmissionState::TimedOut
            ) {
                out.push(Finding::TimedOutSubmission {
                    submission: rec.id,
                    age_ms: age,
                    wait_ms: wait,
                });
            } else if wait >= config.soft_timeout_ms.max(1)
                || age >= config.soft_timeout_ms.max(1) && rec.state != SubmissionState::Completed
            {
                out.push(Finding::SlowSubmission {
                    submission: rec.id,
                    age_ms: age,
                    wait_ms: wait,
                });
            }
        }
        for rec in &inner.failed {
            if rec.state == SubmissionState::TimedOut {
                out.push(Finding::TimedOutSubmission {
                    submission: rec.id,
                    age_ms: rec.age_ms,
                    wait_ms: rec.wait_ms,
                });
            }
        }
        out
    }

    pub fn info(&self, id: SubmissionId) -> Option<SubmissionInfo> {
        let inner = self.lock();
        if let Some(rec) = inner.live.get(&id) {
            return Some(inner.info_of(rec));
        }
        inner
            .recent
            .iter()
            .chain(inner.failed.iter())
            .find(|i| i.id == id)
            .cloned()
    }

    pub fn outcome(&self, id: SubmissionId) -> Option<Outcome> {
        let inner = self.lock();
        if let Some(rec) = inner.live.get(&id) {
            return rec.outcome.clone();
        }
        inner
            .recent
            .iter()
            .chain(inner.failed.iter())
            .find(|i| i.id == id)
            .and_then(|i| i.outcome.clone())
    }

    pub fn live_submissions(&self) -> Vec<SubmissionInfo> {
        let inner = self.lock();
        let mut ids: Vec<_> = inner.live.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter()
            .filter_map(|id| inner.live.get(&id).map(|r| inner.info_of(r)))
            .collect()
    }

    pub fn live_count(&self) -> usize {
        self.lock().live.len()
    }

    pub fn resource_state(&self, id: ResourceId) -> Option<ResourceState> {
        self.lock().resources.get(&id).map(|r| r.state.clone())
    }

    pub fn reclaim_resource(&self, id: ResourceId) -> Result<(), ReclaimError> {
        let mut inner = self.lock();
        let now = inner.now_ms;
        let Some(res) = inner.resources.get_mut(&id) else {
            return Err(ReclaimError::UnknownResource(id));
        };
        match res.state {
            ResourceState::SafeToReclaim => {
                res.state = ResourceState::Reclaimed;
                inner.stats.resources_reclaimed += 1;
                Ok(())
            }
            ResourceState::Abandoned => {
                inner.note(
                    now,
                    Severity::Warn,
                    EventKind::ResourceBlocked,
                    format!("resource {id} not reclaimed: ownership unconfirmed after failure"),
                    None,
                    None,
                    None,
                );
                Err(ReclaimError::UnconfirmedOwnership)
            }
            ResourceState::Reclaimed => Ok(()),
            _ => {
                let holder = res.holders.iter().next().copied().unwrap_or(0);
                Err(ReclaimError::StillReferenced(holder))
            }
        }
    }

    pub fn reclaimable_resources(&self) -> Vec<ResourceId> {
        self.lock()
            .resources
            .iter()
            .filter(|(_, r)| r.state == ResourceState::SafeToReclaim)
            .map(|(id, _)| *id)
            .collect()
    }

    pub fn fences(&self) -> Vec<(FenceKey, u64, Option<String>, usize)> {
        self.lock()
            .fences
            .iter()
            .map(|(k, f)| {
                (
                    *k,
                    f.completed,
                    f.failed.as_ref().map(|x| x.message.clone()),
                    f.waiters.len(),
                )
            })
            .collect()
    }

    pub fn fence_completed(&self, fence: FenceKey) -> u64 {
        self.lock()
            .fences
            .get(&fence)
            .map(|f| f.completed)
            .unwrap_or(0)
    }

    pub fn events(&self) -> Vec<Event> {
        self.lock().events.iter().cloned().collect()
    }

    pub fn recovery_history(&self) -> Vec<RecoveryRecord> {
        self.lock().recoveries.iter().cloned().collect()
    }

    pub fn stats_snapshot(&self) -> (u64, u64, u64, u64, u64, u64, u64, u64, u64, u64) {
        let inner = self.lock();
        let s = &inner.stats;
        (
            s.submissions_created,
            s.submissions_completed,
            s.submissions_failed,
            s.submissions_timed_out,
            s.fence_signals,
            s.fence_duplicates,
            s.fence_stale,
            s.fence_failures,
            s.resources_reclaimed,
            inner.logs_suppressed,
        )
    }

    pub fn create_error(&self, error: CreateError) {
        let mut inner = self.lock();
        let now = inner.now_ms;
        match error {
            CreateError::MissingProducer { dependency, queue } => {
                inner.missing.push_back((None, dependency));
                while inner.missing.len() > 32 {
                    inner.missing.pop_front();
                }
                inner.note(
                    now,
                    Severity::Warn,
                    EventKind::MissingProducer,
                    format!("queue {queue} waits for missing producer {dependency}"),
                    None,
                    Some(queue),
                    None,
                );
            }
            CreateError::DependencyCycle(path) => {
                inner.cycles.push_back(path.clone());
                while inner.cycles.len() > 16 {
                    inner.cycles.pop_front();
                }
                inner.note(
                    now,
                    Severity::Error,
                    EventKind::DependencyCycle,
                    format!("dependency cycle rejected: {path:?}"),
                    None,
                    None,
                    None,
                );
            }
            _ => {}
        }
    }

    pub fn note_device_error(&self, message: &str) {
        let mut inner = self.lock();
        let now = inner.now_ms;
        inner.note(
            now,
            Severity::Error,
            EventKind::DeviceLost,
            message.to_owned(),
            None,
            None,
            None,
        );
    }

    /// Bounded, allocation-light diagnostic snapshot suitable for a crash
    /// report or the tail of a fatal error. It includes the last completed,
    /// submitted and failed submissions, outstanding work, unresolved fences,
    /// cross-queue dependencies, pending waiters, recovery history and the
    /// current memory-pressure label.
    pub fn crash_snapshot(&self, memory_pressure: &str) -> String {
        let inner = self.lock();
        let now = inner.now_ms;
        let mut out = String::with_capacity(SNAPSHOT_MAX);
        let mut push = |line: String| {
            if out.len() + line.len() + 1 >= SNAPSHOT_MAX {
                return;
            }
            out.push_str(&line);
            out.push('\n');
        };
        push(format!(
            "=== GPU SYNC SNAPSHOT t={} ms pressure={} ===",
            now, memory_pressure
        ));
        push(format!(
            "device={} live={} queues={} fences={} resources={} events_suppressed={}",
            match &inner.device {
                DeviceState::Alive => "alive".to_owned(),
                DeviceState::Lost(f) => format!("lost({})", f.message),
            },
            inner.live.len(),
            inner.queues.len(),
            inner.fences.len(),
            inner.resources.len(),
            inner.logs_suppressed
        ));
        push(format!(
            "stats created={} completed={} failed={} timed_out={} signals={} duplicates={} stale={} fence_failed={} reclaimed={}",
            inner.stats.submissions_created,
            inner.stats.submissions_completed,
            inner.stats.submissions_failed,
            inner.stats.submissions_timed_out,
            inner.stats.fence_signals,
            inner.stats.fence_duplicates,
            inner.stats.fence_stale,
            inner.stats.fence_failures,
            inner.stats.resources_reclaimed
        ));
        let clip = |text: &str, n: usize| text.chars().take(n).collect::<String>();
        let summary = |tag: &str, item: &Option<SubmissionInfo>| -> String {
            match item {
                Some(i) => format!(
                    "{tag} #{} queue={} state={} fence={} outcome={} failure={}",
                    i.id,
                    i.queue,
                    i.state.name(),
                    i.fence
                        .map(|(f, v)| format!("{:#x}@{}", f.0, v))
                        .unwrap_or_else(|| "-".to_owned()),
                    i.outcome.as_ref().map(|o| o.name()).unwrap_or("-"),
                    i.failure
                        .as_ref()
                        .map(|f| format!("{}:{}", f.kind.name(), clip(&f.message, 160)))
                        .unwrap_or_else(|| "-".to_owned())
                ),
                None => format!("{tag} -"),
            }
        };
        push(summary("last_completed", &inner.last_completed));
        push(summary("last_submitted", &inner.last_submitted));
        push(summary("last_failed", &inner.last_failed));
        push("outstanding:".to_owned());
        let mut ids: Vec<_> = inner.live.keys().copied().collect();
        ids.sort_unstable();
        for id in ids.iter().take(12) {
            if let Some(rec) = inner.live.get(id) {
                let info = inner.info_of(rec);
                push(format!(
                    " #{} q={}({}) st={} deps={:?} pend={:?} fence={} age={} wait={} res={} out={} fail={}",
                    info.id,
                    info.queue,
                    info.queue_kind.name(),
                    info.state.name(),
                    info.deps,
                    info.unsatisfied,
                    info.fence
                        .map(|(f, v)| format!("{:#x}@{}", f.0, v))
                        .unwrap_or_else(|| "-".to_owned()),
                    info.age_ms,
                    info.wait_ms,
                    info.resources.len(),
                    info.outcome.as_ref().map(|o| o.name()).unwrap_or("-"),
                    info.failure
                        .as_ref()
                        .map(|f| clip(&f.message, 160))
                        .unwrap_or_else(|| "-".to_owned())
                ));
            }
        }
        if ids.len() > 12 {
            push(format!(" ... {} more live submissions", ids.len() - 12));
        }
        push("unresolved_fences:".to_owned());
        let mut fence_keys: Vec<_> = inner.fences.keys().copied().collect();
        fence_keys.sort_unstable();
        for key in fence_keys.into_iter().take(12) {
            let rec = &inner.fences[&key];
            if rec.waiters.is_empty() && rec.failed.is_none() {
                continue;
            }
            let oldest = rec
                .waiters
                .iter()
                .map(|w| now.saturating_sub(w.since_ms))
                .max()
                .unwrap_or(0);
            let expected = rec
                .waiters
                .iter()
                .map(|w| w.expected)
                .max()
                .unwrap_or(rec.completed);
            let waiters: Vec<String> = rec
                .waiters
                .iter()
                .take(6)
                .map(|w| {
                    format!(
                        "q{}:s{}@{}",
                        w.queue.unwrap_or(0),
                        w.submission.unwrap_or(0),
                        w.expected
                    )
                })
                .collect();
            let producer_queues: Vec<String> = rec
                .waiters
                .iter()
                .filter(|w| w.expected > rec.completed)
                .filter_map(|w| {
                    rec.producer_queues
                        .get(&w.expected)
                        .map(|q| format!("{}:q{}", w.expected, q))
                })
                .collect();
            push(format!(
                " {:#x} completed={} expected={} producer_q={} failed={} waiters={} oldest_wait={}ms waiters=[{}]",
                key.0,
                rec.completed,
                expected,
                if producer_queues.is_empty() {
                    "-".to_owned()
                } else {
                    producer_queues.join(",")
                },
                rec.failed
                    .as_ref()
                    .map(|f| format!("{}:{}", f.kind.name(), f.message))
                    .unwrap_or_else(|| "-".to_owned()),
                rec.waiters.len(),
                oldest,
                waiters.join(",")
            ));
        }
        push("cross_queue_dependencies:".to_owned());
        for rec in inner.live.values().take(12) {
            if !rec.deps.is_empty() {
                for dep in &rec.deps {
                    push(format!(
                        " #{} -> #{} ({})",
                        rec.id,
                        dep,
                        if rec.unsatisfied.contains(dep) {
                            "pending"
                        } else {
                            "satisfied"
                        }
                    ));
                }
            }
            if let Some((fence, expected)) = rec.fence {
                let producer = inner
                    .fences
                    .get(&fence)
                    .and_then(|f| f.producers.get(&expected))
                    .copied();
                push(format!(
                    " #{} fence {:#x}@{} producer={}",
                    rec.id,
                    fence.0,
                    expected,
                    producer
                        .map(|p| format!("#{p}"))
                        .unwrap_or_else(|| "unknown".to_owned())
                ));
            }
        }
        push("recovery_history:".to_owned());
        for r in inner.recoveries.iter().rev().take(6) {
            push(format!(
                " t={} {} [{}] {} -> {}",
                r.at_ms,
                r.level.name(),
                r.action,
                r.outcome,
                r.submission
                    .map(|s| format!("sub #{s}"))
                    .or_else(|| r.queue.map(|q| format!("queue {q}")))
                    .unwrap_or_default()
            ));
        }
        push("recent_completed_failed:".to_owned());
        for item in inner.recent.iter().rev().take(6) {
            push(format!(
                " #{} q={} {} fence={} at={} outcome={}",
                item.id,
                item.queue,
                item.state.name(),
                item.fence
                    .map(|(f, v)| format!("{:#x}@{}", f.0, v))
                    .unwrap_or_else(|| "-".to_owned()),
                item.updated_ms,
                item.outcome.as_ref().map(|o| o.name()).unwrap_or("-")
            ));
        }
        for item in inner.failed.iter().rev().take(4) {
            push(format!(
                " FAILED #{} q={} {} fence={} metal={} msg={}",
                item.id,
                item.queue,
                item.state.name(),
                item.fence
                    .map(|(f, v)| format!("{:#x}@{}", f.0, v))
                    .unwrap_or_else(|| "-".to_owned()),
                item.failure
                    .as_ref()
                    .and_then(|f| f.metal.as_ref())
                    .map(|m| clip(&m.summary(), 240))
                    .unwrap_or_else(|| "none".to_owned()),
                item.failure
                    .as_ref()
                    .map(|f| clip(&f.message, 160))
                    .unwrap_or_default()
            ));
        }
        out
    }
}

fn submission_age_wait(rec: &SubmissionRecord, now: u64) -> (u64, u64) {
    let age = now.saturating_sub(rec.created_ms);
    let dep_wait = rec
        .dep_wait_since_ms
        .map(|t| now.saturating_sub(t))
        .unwrap_or(0);
    let gpu_wait = if matches!(
        rec.state,
        SubmissionState::Submitted | SubmissionState::Executing
    ) {
        rec.gpu_wait_since_ms
            .or(rec.submitted_ms)
            .map(|t| now.saturating_sub(t))
            .unwrap_or(0)
    } else {
        0
    };
    (age, dep_wait.max(gpu_wait))
}

impl Inner {
    fn info_of(&self, rec: &SubmissionRecord) -> SubmissionInfo {
        let (age_ms, wait_ms) = submission_age_wait(rec, self.now_ms);
        SubmissionInfo {
            id: rec.id,
            queue: rec.queue,
            queue_kind: rec.queue_kind,
            state: rec.state,
            deps: rec.deps.clone(),
            dependents: rec.dependents.iter().copied().collect(),
            unsatisfied: rec.unsatisfied.iter().copied().collect(),
            resources: rec.resources.clone(),
            created_ms: rec.created_ms,
            updated_ms: rec.updated_ms,
            submitted_ms: rec.submitted_ms,
            executing_ms: rec.executing_ms,
            age_ms,
            wait_ms,
            fence: rec.fence,
            failure: rec.failure.clone(),
            outcome: rec.outcome.clone(),
            recovery: rec.recovery.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn note(
        &mut self,
        at_ms: u64,
        severity: Severity,
        kind: EventKind,
        message: String,
        submission: Option<SubmissionId>,
        queue: Option<QueueId>,
        fence: Option<FenceKey>,
    ) {
        let key = (
            kind,
            fence
                .map(|f| f.0 as u64)
                .unwrap_or(queue.unwrap_or(submission.unwrap_or(0))),
        );
        let entry = self.throttle.entry(key).or_insert((0, at_ms));
        entry.0 = entry.0.saturating_add(1);
        let emit =
            entry.0 <= self.max_events_per_key || at_ms.saturating_sub(entry.1) >= self.throttle_ms;
        if !emit {
            self.logs_suppressed = self.logs_suppressed.saturating_add(1);
            return;
        }
        entry.1 = at_ms;
        let event = Event {
            at_ms,
            severity,
            kind,
            message,
            submission,
            queue,
            fence,
        };
        if self.events.len() >= self.event_limit {
            self.events.pop_front();
        }
        self.events.push_back(event);
        if self.throttle.len() > 512 {
            self.throttle
                .retain(|_, (_, last)| at_ms.saturating_sub(*last) < self.throttle_ms);
        }
    }

    fn record_recovery(
        &mut self,
        level: RecoveryLevel,
        action: impl Into<String>,
        outcome: impl Into<String>,
        at_ms: u64,
        submission: Option<SubmissionId>,
        queue: Option<QueueId>,
    ) -> RecoveryRecord {
        let rec = RecoveryRecord {
            level,
            action: action.into(),
            outcome: outcome.into(),
            at_ms,
            submission,
            queue,
        };
        if self.recoveries.len() >= 16 {
            self.recoveries.pop_front();
        }
        self.recoveries.push_back(rec.clone());
        rec
    }

    fn create(
        &mut self,
        queue: QueueId,
        deps: &[SubmissionId],
        resources: &[ResourceId],
        now: u64,
    ) -> Result<SubmissionId, CreateError> {
        if let DeviceState::Lost(f) = &self.device {
            return Err(CreateError::DeviceLost(f.message.clone()));
        }
        let Some(q) = self.queues.get(&queue) else {
            return Err(CreateError::MissingProducer {
                dependency: 0,
                queue,
            });
        };
        if q.stalled {
            return Err(CreateError::QueueStalled(queue));
        }
        let kind = q.kind;
        let mut known_deps = Vec::new();
        let mut failed_dep = None;
        for &dep in deps {
            if dep == 0 {
                return Err(CreateError::MissingProducer {
                    dependency: dep,
                    queue,
                });
            }
            if self.live.contains_key(&dep) {
                known_deps.push(dep);
            } else if let Some((_, outcome)) = self.terminal.iter().find(|(id, _)| *id == dep) {
                if matches!(outcome, Outcome::Completed) {
                    known_deps.push(dep);
                } else {
                    failed_dep = Some(dep);
                    break;
                }
            } else {
                self.missing.push_back((None, dep));
                while self.missing.len() > 32 {
                    self.missing.pop_front();
                }
                return Err(CreateError::MissingProducer {
                    dependency: dep,
                    queue,
                });
            }
        }
        self.next_submission += 1;
        let id = self.next_submission;
        let mut unsatisfied = BTreeSet::new();
        for &dep in &known_deps {
            if self.live.contains_key(&dep) {
                unsatisfied.insert(dep);
                if let Some(parent) = self.live.get_mut(&dep) {
                    parent.dependents.insert(id);
                }
            }
        }
        let mut resources: Vec<ResourceId> = resources.to_vec();
        resources.sort_unstable();
        resources.dedup();
        let rec = SubmissionRecord {
            id,
            queue,
            queue_kind: kind,
            state: SubmissionState::Created,
            deps: known_deps,
            dependents: BTreeSet::new(),
            unsatisfied,
            resources: resources.clone(),
            created_ms: now,
            updated_ms: now,
            submitted_ms: None,
            executing_ms: None,
            dep_wait_since_ms: None,
            gpu_wait_since_ms: None,
            fence: None,
            failure: None,
            outcome: None,
            recovery: None,
        };
        for rid in &resources {
            let res = self
                .resources
                .entry(*rid)
                .or_insert_with(|| ResourceRecord {
                    state: ResourceState::Allocated,
                    holders: BTreeSet::new(),
                    abandoned: false,
                });
            if res.state == ResourceState::Reclaimed || res.state == ResourceState::SafeToReclaim {
                res.state = ResourceState::Allocated;
                res.abandoned = false;
            }
            res.holders.insert(id);
        }
        self.live.insert(id, rec);
        if let Some(q) = self.queues.get_mut(&queue) {
            q.last_submission = Some(id);
        }
        self.stats.submissions_created += 1;
        if let Some(dep) = failed_dep {
            let cause = self
                .terminal
                .iter()
                .find(|(id, _)| *id == dep)
                .and_then(|(_, o)| o.failure().cloned())
                .unwrap_or_else(|| Failure::submission("dependency did not complete"));
            let mut report = RecoveryReport::default();
            self.fail_recursive(
                id,
                Failure::dependency_failed(dep, &cause),
                now,
                &mut report,
            );
        }
        self.refresh_resources_for(id, now);
        Ok(id)
    }

    fn validate_dependency(
        &self,
        submission: SubmissionId,
        dependency: SubmissionId,
    ) -> Result<(), CreateError> {
        if dependency == submission {
            return Err(CreateError::DependencyCycle(vec![submission, submission]));
        }
        let Some(dep_rec) = self.live.get(&dependency) else {
            if self
                .terminal
                .iter()
                .any(|(id, outcome)| *id == dependency && matches!(outcome, Outcome::Completed))
            {
                return Ok(());
            }
            if self.terminal.iter().any(|(id, _)| *id == dependency) {
                return Ok(());
            }
            return Err(CreateError::MissingProducer {
                dependency,
                queue: self.live.get(&submission).map(|r| r.queue).unwrap_or(0),
            });
        };
        let _ = dep_rec;
        // Adding submission -> dependency creates a cycle if dependency can
        // already reach submission by following dependencies.
        let mut stack = vec![dependency];
        let mut parent: HashMap<SubmissionId, SubmissionId> = HashMap::new();
        let mut seen = BTreeSet::new();
        while let Some(cur) = stack.pop() {
            if cur == submission {
                let mut chain = vec![submission];
                let mut at = submission;
                while at != dependency {
                    match parent.get(&at) {
                        Some(next) => {
                            at = *next;
                            chain.push(at);
                        }
                        None => break,
                    }
                }
                chain.reverse();
                let mut path = vec![submission];
                path.extend(chain);
                return Err(CreateError::DependencyCycle(path));
            }
            if !seen.insert(cur) {
                continue;
            }
            if let Some(rec) = self.live.get(&cur) {
                for &next in &rec.deps {
                    if self.live.contains_key(&next) && !seen.contains(&next) {
                        parent.insert(next, cur);
                        stack.push(next);
                    }
                }
            }
        }
        Ok(())
    }

    fn add_dependency(&mut self, submission: SubmissionId, dependency: SubmissionId, now: u64) {
        let dep_live = self.live.contains_key(&dependency);
        let dep_failed = !dep_live
            && self
                .terminal
                .iter()
                .any(|(id, o)| *id == dependency && !matches!(o, Outcome::Completed));
        if let Some(dep_rec) = self.live.get_mut(&dependency) {
            dep_rec.dependents.insert(submission);
        }
        let (unsatisfied_empty, fence_pending) = if let Some(rec) = self.live.get_mut(&submission) {
            if !rec.deps.contains(&dependency) {
                rec.deps.push(dependency);
            }
            if dep_live {
                rec.unsatisfied.insert(dependency);
            } else if dep_failed {
                // The consumer is failed below; keep the edge for diagnostics.
            }
            (rec.unsatisfied.is_empty(), rec.fence.is_some())
        } else {
            return;
        };
        if dep_failed {
            let cause = self
                .terminal
                .iter()
                .find(|(id, _)| *id == dependency)
                .and_then(|(_, o)| o.failure().cloned())
                .unwrap_or_else(|| Failure::submission("dependency did not complete"));
            let mut report = RecoveryReport::default();
            self.fail_recursive(
                submission,
                Failure::dependency_failed(dependency, &cause),
                now,
                &mut report,
            );
        } else if !unsatisfied_empty || fence_pending {
            if let Some(rec) = self.live.get_mut(&submission) {
                if rec.dep_wait_since_ms.is_none() {
                    rec.dep_wait_since_ms = Some(now);
                }
                rec.updated_ms = now;
            }
            self.refresh_resources_for(submission, now);
        }
    }

    fn transition(
        &mut self,
        id: SubmissionId,
        to: SubmissionState,
        now: u64,
    ) -> Result<(), TransitionError> {
        if !SubmissionState::allowed(
            self.live
                .get(&id)
                .map(|r| r.state)
                .unwrap_or(SubmissionState::Completed),
            to,
        ) {
            let from = self.live.get(&id).map(|r| r.state);
            if let Some(from) = from {
                self.note(
                    now,
                    Severity::Warn,
                    EventKind::InvalidTransition,
                    format!("submission {id}: {} -> {} rejected", from.name(), to.name()),
                    Some(id),
                    self.live.get(&id).map(|r| r.queue),
                    None,
                );
                return Err(TransitionError::InvalidTransition {
                    submission: id,
                    from,
                    to,
                });
            }
            return Err(TransitionError::UnknownSubmission(id));
        }
        if let DeviceState::Lost(f) = &self.device
            && matches!(to, SubmissionState::Submitted | SubmissionState::Executing)
        {
            return Err(TransitionError::DeviceLost(f.message.clone()));
        }
        let queue = self.live.get(&id).map(|r| r.queue).unwrap_or(0);
        if matches!(to, SubmissionState::Submitted | SubmissionState::Executing) {
            if let Some(q) = self.queues.get(&queue)
                && q.stalled
            {
                return Err(TransitionError::QueueStalled(queue));
            }
            let pending: Vec<SubmissionId> = self
                .live
                .get(&id)
                .map(|r| r.unsatisfied.iter().copied().collect())
                .unwrap_or_default();
            if !pending.is_empty() {
                return Err(TransitionError::DependenciesPending(pending));
            }
        }
        match to {
            SubmissionState::Completed => {
                let Some(rec) = self.live.remove(&id) else {
                    return Err(TransitionError::UnknownSubmission(id));
                };
                let mut rec = rec;
                rec.state = SubmissionState::Completed;
                rec.updated_ms = now;
                rec.outcome = Some(Outcome::Completed);
                rec.dep_wait_since_ms = None;
                rec.gpu_wait_since_ms = None;
                let info = self.info_of(&rec);
                self.stats.submissions_completed += 1;
                self.last_completed = Some(info.clone());
                self.remember_terminal(id, Outcome::Completed, info.clone());
                for rid in &rec.resources {
                    if let Some(res) = self.resources.get_mut(rid) {
                        res.holders.remove(&id);
                    }
                    self.refresh_resource(*rid);
                }
                let dependents: Vec<SubmissionId> = rec.dependents.iter().copied().collect();
                for dep in dependents {
                    let pending = self.submission_fence_pending(dep);
                    if let Some(dep_rec) = self.live.get_mut(&dep) {
                        dep_rec.unsatisfied.remove(&id);
                        dep_rec.updated_ms = now;
                        let waiting = !dep_rec.unsatisfied.is_empty() || pending;
                        if !waiting {
                            dep_rec.dep_wait_since_ms = None;
                        }
                    }
                    self.refresh_resources_for(dep, now);
                }
                Ok(())
            }
            _ => {
                let mut became_submitted = false;
                {
                    let Some(rec) = self.live.get_mut(&id) else {
                        return Err(TransitionError::UnknownSubmission(id));
                    };
                    rec.state = to;
                    rec.updated_ms = now;
                    match to {
                        SubmissionState::Submitted => {
                            rec.submitted_ms = Some(now);
                            rec.gpu_wait_since_ms = Some(now);
                            if rec.dep_wait_since_ms.is_none() && !rec.unsatisfied.is_empty() {
                                rec.dep_wait_since_ms = Some(now);
                            }
                            became_submitted = true;
                        }
                        SubmissionState::Executing => {
                            if rec.executing_ms.is_none() {
                                rec.executing_ms = Some(now);
                            }
                        }
                        _ => {}
                    }
                }
                if became_submitted && let Some(rec) = self.live.get(&id) {
                    let info = self.info_of(rec);
                    self.last_submitted = Some(info);
                }
                self.refresh_resources_for(id, now);
                Ok(())
            }
        }
    }

    fn submission_fence_pending(&self, submission: SubmissionId) -> bool {
        self.fences.values().any(|f| {
            f.failed.is_none() && f.waiters.iter().any(|w| w.submission == Some(submission))
        })
    }

    fn refresh_resources_for(&mut self, id: SubmissionId, now: u64) {
        let Some(rec) = self.live.get(&id) else {
            return;
        };
        let waiting = !rec.unsatisfied.is_empty() || self.submission_fence_pending(id);
        if waiting && rec.dep_wait_since_ms.is_none() {
            if let Some(rec) = self.live.get_mut(&id) {
                rec.dep_wait_since_ms = Some(now);
            }
        } else if !waiting && let Some(rec) = self.live.get_mut(&id) {
            rec.dep_wait_since_ms = None;
        }
        let resources = self
            .live
            .get(&id)
            .map(|r| r.resources.clone())
            .unwrap_or_default();
        for rid in resources {
            self.refresh_resource(rid);
        }
    }

    fn refresh_resource(&mut self, rid: ResourceId) {
        let Some(existing) = self.resources.get(&rid) else {
            return;
        };
        if existing.state == ResourceState::Reclaimed {
            return;
        }
        let abandoned = existing.abandoned;
        let stored: Vec<SubmissionId> = existing.holders.iter().copied().collect();
        let live_holders: Vec<SubmissionId> = stored
            .iter()
            .copied()
            .filter(|id| self.live.contains_key(id))
            .collect();
        if abandoned {
            if let Some(res) = self.resources.get_mut(&rid) {
                res.holders = live_holders.into_iter().collect();
                res.state = ResourceState::Abandoned;
            }
            return;
        }
        if live_holders.is_empty() {
            if let Some(res) = self.resources.get_mut(&rid) {
                res.holders.clear();
                res.state = ResourceState::SafeToReclaim;
            }
            return;
        }
        let mut state = ResourceState::Allocated;
        let mut waiting = false;
        for id in &live_holders {
            if let Some(rec) = self.live.get(id) {
                let next = match rec.state {
                    SubmissionState::Created => ResourceState::Allocated,
                    SubmissionState::Recorded => ResourceState::Recorded,
                    SubmissionState::Queued => ResourceState::Queued,
                    SubmissionState::Submitted | SubmissionState::Executing => {
                        ResourceState::Executing
                    }
                    _ => ResourceState::Queued,
                };
                state = match (state, next) {
                    (ResourceState::Executing, _) | (_, ResourceState::Executing) => {
                        ResourceState::Executing
                    }
                    (ResourceState::Queued, _) | (_, ResourceState::Queued) => {
                        ResourceState::Queued
                    }
                    (ResourceState::Recorded, _) | (_, ResourceState::Recorded) => {
                        ResourceState::Recorded
                    }
                    _ => ResourceState::Allocated,
                };
                if rec.state != SubmissionState::Executing
                    && (!rec.unsatisfied.is_empty()
                        || self.fences.values().any(|f| {
                            f.failed.is_none()
                                && f.waiters.iter().any(|w| w.submission == Some(*id))
                        }))
                {
                    waiting = true;
                }
            }
        }
        if waiting {
            state = ResourceState::WaitingDependency;
        }
        if let Some(res) = self.resources.get_mut(&rid) {
            res.state = state;
        }
    }

    fn remember_terminal(&mut self, id: SubmissionId, outcome: Outcome, info: SubmissionInfo) {
        if self.recent.len() >= self.history_limit {
            self.recent.pop_front();
        }
        self.recent.push_back(info);
        if self.terminal.len() >= self.history_limit.max(32) {
            self.terminal.pop_front();
        }
        self.terminal.push_back((id, outcome));
    }

    fn fail_recursive(
        &mut self,
        id: SubmissionId,
        failure: Failure,
        now: u64,
        report: &mut RecoveryReport,
    ) {
        self.fail_recursive_as(id, failure, SubmissionState::Failed, now, report);
    }

    fn fail_recursive_as(
        &mut self,
        id: SubmissionId,
        failure: Failure,
        terminal: SubmissionState,
        now: u64,
        report: &mut RecoveryReport,
    ) {
        let mut work: VecDeque<(SubmissionId, Failure, SubmissionState)> = VecDeque::new();
        work.push_back((id, failure, terminal));
        let mut visited = BTreeSet::new();
        while let Some((cur, why, state)) = work.pop_front() {
            if !visited.insert(cur) {
                continue;
            }
            let Some(mut rec) = self.live.remove(&cur) else {
                continue;
            };
            if rec.state.terminal() {
                continue;
            }
            let gpu_owned = matches!(
                rec.state,
                SubmissionState::Submitted | SubmissionState::Executing
            );
            rec.state = state;
            rec.updated_ms = now;
            rec.failure = Some(why.clone());
            rec.outcome = Some(match state {
                SubmissionState::TimedOut => Outcome::TimedOut(why.message.clone()),
                SubmissionState::Cancelled => Outcome::Cancelled(why.message.clone()),
                _ => Outcome::Failed(why.clone()),
            });
            rec.dep_wait_since_ms = None;
            rec.gpu_wait_since_ms = None;
            let info = self.info_of(&rec);
            if state == SubmissionState::TimedOut {
                self.stats.submissions_timed_out += 1;
            } else {
                self.stats.submissions_failed += 1;
            }
            self.last_failed = Some(info.clone());
            if self.failed.len() >= self.failed_limit {
                self.failed.pop_front();
            }
            self.failed.push_back(info.clone());
            self.remember_terminal(cur, Outcome::Failed(why.clone()), info);
            for rid in &rec.resources {
                if let Some(res) = self.resources.get_mut(rid) {
                    res.holders.remove(&cur);
                    if gpu_owned {
                        res.abandoned = true;
                        report.resources_pinned += 1;
                    }
                }
                self.refresh_resource(*rid);
            }
            report.failed.push(cur);
            for &dependent in &rec.dependents {
                if let Some(dep) = self.live.get_mut(&dependent) {
                    dep.unsatisfied.remove(&cur);
                    dep.updated_ms = now;
                }
                work.push_back((
                    dependent,
                    Failure::dependency_failed(cur, &why),
                    SubmissionState::Failed,
                ));
            }
            // Fences this submission was expected to signal fail only when the
            // value it owned was not reached yet.
            let produced: Vec<FenceKey> = self
                .fences
                .iter()
                .filter(|(_, f)| {
                    f.failed.is_none()
                        && f.producers
                            .iter()
                            .any(|(v, id)| *id == cur && f.completed < *v)
                })
                .map(|(k, _)| *k)
                .collect();
            for fence in produced {
                self.fail_fence(fence, why.clone(), now, report);
            }
        }
    }

    fn cancel_recursive(
        &mut self,
        id: SubmissionId,
        reason: String,
        now: u64,
        report: &mut RecoveryReport,
    ) {
        let Some(rec) = self.live.get(&id) else {
            return;
        };
        if matches!(
            rec.state,
            SubmissionState::Submitted | SubmissionState::Executing
        ) {
            let mut inner_report = RecoveryReport::default();
            self.fail_recursive(
                id,
                Failure::cancelled(reason.clone()),
                now,
                &mut inner_report,
            );
            for failed in &inner_report.failed {
                if let Some(info) = self.failed.iter_mut().rev().find(|i| i.id == *failed) {
                    info.state = SubmissionState::Cancelled;
                    info.outcome = Some(Outcome::Cancelled(reason.clone()));
                }
                if let Some((_, outcome)) = self
                    .terminal
                    .iter_mut()
                    .rev()
                    .find(|(sid, _)| sid == failed)
                {
                    *outcome = Outcome::Cancelled(reason.clone());
                }
            }
            report.failed.extend(inner_report.failed);
            report.failed_fences.extend(inner_report.failed_fences);
            report.stalled_queues.extend(inner_report.stalled_queues);
            report.resources_pinned += inner_report.resources_pinned;
            return;
        }
        let gpu_owned = false;
        let mut rec = self.live.remove(&id).unwrap();
        rec.state = SubmissionState::Cancelled;
        rec.updated_ms = now;
        rec.outcome = Some(Outcome::Cancelled(reason.clone()));
        let info = self.info_of(&rec);
        self.remember_terminal(id, Outcome::Cancelled(reason.clone()), info);
        report.failed.push(id);
        for rid in &rec.resources {
            if let Some(res) = self.resources.get_mut(rid) {
                res.holders.remove(&id);
                if gpu_owned {
                    res.abandoned = true;
                }
            }
            self.refresh_resource(*rid);
        }
        let dependents: Vec<SubmissionId> = rec.dependents.iter().copied().collect();
        for dependent in dependents {
            self.fail_recursive(
                dependent,
                Failure::dependency_failed(id, &Failure::cancelled(reason.clone())),
                now,
                report,
            );
        }
    }

    fn fail_fence(
        &mut self,
        fence: FenceKey,
        failure: Failure,
        now: u64,
        report: &mut RecoveryReport,
    ) {
        // A fence can fail before anyone waits or signals it (for example a
        // device failure or a failed copy worker). Create its record so a
        // later wait observes the failure instead of registering forever.
        let rec = self.fences.entry(fence).or_default();
        if rec.failed.is_some() {
            return;
        }
        rec.failed = Some(failure.clone());
        let waiters = std::mem::take(&mut rec.waiters);
        let completed = rec.completed;
        if !report.failed_fences.contains(&fence) {
            report.failed_fences.push(fence);
        }
        let mut consumers: Vec<(SubmissionId, Failure)> = Vec::new();
        let mut stalled: Vec<QueueId> = Vec::new();
        let producers = rec.producers.clone();
        for waiter in waiters {
            if waiter.expected > completed {
                if let Some(queue) = waiter.queue
                    && self.queues.get_mut(&queue).is_some_and(|q| !q.stalled)
                {
                    if let Some(q) = self.queues.get_mut(&queue) {
                        q.stalled = true;
                    }
                    stalled.push(queue);
                    if !report.stalled_queues.contains(&queue) {
                        report.stalled_queues.push(queue);
                    }
                }
                if let Some(submission) = waiter.submission {
                    let producer = producers
                        .iter()
                        .find(|(v, _)| **v == waiter.expected)
                        .map(|(_, id)| *id)
                        .unwrap_or(0);
                    consumers.push((submission, Failure::dependency_failed(producer, &failure)));
                }
            }
        }
        self.stats.fence_failures += 1;
        self.note(
            now,
            Severity::Error,
            EventKind::FenceFailed,
            format!("fence {:#x} failed: {}", fence.0, failure.message),
            None,
            None,
            Some(fence),
        );
        for (submission, why) in consumers {
            let mut reason = why;
            reason.message = format!(
                "{} (fence {:#x} failed: {})",
                reason.message, fence.0, failure.message
            );
            self.fail_recursive(submission, reason, now, report);
        }
        for queue in stalled {
            self.record_recovery(
                RecoveryLevel::Queue,
                format!("queue {queue} waits on failed fence {:#x}", fence.0),
                "dependent queue stalled",
                now,
                None,
                Some(queue),
            );
        }
    }

    fn stall_queue(
        &mut self,
        queue: QueueId,
        reason: String,
        now: u64,
        report: &mut RecoveryReport,
    ) {
        if let Some(q) = self.queues.get_mut(&queue) {
            q.stalled = true;
        }
        if !report.stalled_queues.contains(&queue) {
            report.stalled_queues.push(queue);
        }
        let ids: Vec<SubmissionId> = self
            .live
            .values()
            .filter(|s| s.queue == queue)
            .map(|s| s.id)
            .collect();
        for id in ids {
            let failure = Failure::queue_stalled(queue, reason.clone());
            self.fail_recursive(id, failure, now, report);
        }
        // Fence values produced by this queue may never be signalled.
        let fences: Vec<FenceKey> = self
            .fences
            .iter()
            .filter(|(_, f)| {
                f.failed.is_none()
                    && f.waiters.iter().any(|w| {
                        w.expected > f.completed
                            && (f.producer_queues.get(&w.expected) == Some(&queue)
                                || w.queue == Some(queue))
                    })
            })
            .map(|(k, _)| *k)
            .collect();
        for fence in fences {
            self.fail_fence(
                fence,
                Failure::queue_stalled(queue, reason.clone()),
                now,
                report,
            );
        }
        self.note(
            now,
            Severity::Error,
            EventKind::QueueStalled,
            format!("queue {queue} stalled: {reason}"),
            None,
            Some(queue),
            None,
        );
        let failed = report.failed.len();
        self.record_recovery(
            RecoveryLevel::Queue,
            format!("queue {queue} stalled: {reason}"),
            format!("{failed} submissions failed in this recovery"),
            now,
            None,
            Some(queue),
        );
    }

    fn device_lost(&mut self, reason: String, now: u64, report: &mut RecoveryReport) {
        if matches!(self.device, DeviceState::Lost(_)) {
            return;
        }
        let failure = Failure::device_lost(reason.clone());
        self.device = DeviceState::Lost(failure.clone());
        for q in self.queues.values_mut() {
            q.stalled = true;
        }
        let ids: Vec<SubmissionId> = self.live.keys().copied().collect();
        for id in ids {
            self.fail_recursive(id, failure.clone(), now, report);
        }
        let fence_keys: Vec<FenceKey> = self.fences.keys().copied().collect();
        for fence in fence_keys {
            if self.fences.get(&fence).is_some_and(|f| f.failed.is_none()) {
                self.fail_fence(fence, failure.clone(), now, report);
            } else if let Some(f) = self.fences.get_mut(&fence) {
                f.waiters.clear();
            }
        }
        // Confirmed device termination: ownership of all remaining GPU work
        // has ended, so resources can be released. This is not a reset and
        // does not make the device available again.
        let released = self.release_all_resources();
        report.resources_released += released;
        self.note(
            now,
            Severity::Error,
            EventKind::DeviceLost,
            format!("device marked unavailable: {reason}"),
            None,
            None,
            None,
        );
        self.record_recovery(
            RecoveryLevel::Device,
            format!("device lost: {reason}"),
            format!(
                "failed {} submissions, released {} resources",
                report.failed.len(),
                released
            ),
            now,
            None,
            None,
        );
    }

    fn release_all_resources(&mut self) -> usize {
        let mut released = 0;
        for res in self.resources.values_mut() {
            if res.state != ResourceState::Reclaimed {
                res.holders.clear();
                res.abandoned = false;
                res.state = ResourceState::SafeToReclaim;
                released += 1;
            }
        }
        released
    }

    fn fence_signal(
        &mut self,
        fence: FenceKey,
        value: u64,
        producer: Option<SubmissionId>,
        producer_queue: Option<QueueId>,
        now: u64,
    ) -> SignalOutcome {
        let rec = self.fences.entry(fence).or_default();
        if let Some(f) = &rec.failed {
            return SignalOutcome::Rejected {
                reason: format!("fence {:#x} failed: {}", fence.0, f.message),
            };
        }
        if value < rec.completed {
            rec.stale += 1;
            rec.last_stale_attempt = Some(value);
            self.stats.fence_stale += 1;
            let current = rec.completed;
            self.note(
                now,
                Severity::Warn,
                EventKind::FenceStale,
                format!(
                    "fence {:#x}: stale signal {value} below completed {current}; ignored",
                    fence.0
                ),
                producer,
                producer_queue,
                Some(fence),
            );
            return SignalOutcome::Stale {
                current,
                attempted: value,
            };
        }
        if value == rec.completed {
            rec.duplicates += 1;
            self.stats.fence_duplicates += 1;
            if let Some(p) = producer
                && !rec.producers.contains_key(&value)
            {
                remember_producer(rec, value, p);
            }
            if let Some(queue) = producer_queue {
                remember_producer_queue(rec, value, queue);
            }
            self.note(
                now,
                Severity::Info,
                EventKind::FenceDuplicate,
                format!(
                    "fence {:#x}: duplicate signal {value} handled idempotently",
                    fence.0
                ),
                producer,
                producer_queue,
                Some(fence),
            );
            return SignalOutcome::Duplicate { value };
        }
        let previous = rec.completed;
        rec.completed = value;
        rec.last_signal_ms = Some(now);
        rec.signals += 1;
        if let Some(p) = producer {
            remember_producer(rec, value, p);
        }
        if let Some(queue) = producer_queue {
            remember_producer_queue(rec, value, queue);
        }
        let mut satisfied = Vec::new();
        let mut remaining = Vec::new();
        for w in rec.waiters.drain(..) {
            if w.expected <= value {
                satisfied.push(w);
            } else {
                remaining.push(w);
            }
        }
        rec.waiters = remaining;
        self.stats.fence_signals += 1;
        for waiter in satisfied {
            if let Some(consumer) = waiter.submission {
                if let Some(consumer_rec) = self.live.get_mut(&consumer) {
                    if consumer_rec.unsatisfied.is_empty() {
                        consumer_rec.dep_wait_since_ms = None;
                    }
                    consumer_rec.updated_ms = now;
                }
                self.refresh_resources_for(consumer, now);
            }
        }
        SignalOutcome::Advanced { previous, value }
    }

    /// Keep metadata bounded during long runs. Records with live holders,
    /// abandoned resources or failed fences stay; only finished bookkeeping
    /// is evicted, oldest first (BTreeMap key order).
    fn prune_tables(&mut self) {
        const MAX_RESOURCES: usize = 4096;
        const MAX_FENCES: usize = 8192;
        if self.resources.len() > MAX_RESOURCES {
            let excess = self.resources.len() - MAX_RESOURCES;
            let removable: Vec<ResourceId> = self
                .resources
                .iter()
                .filter(|(_, r)| {
                    r.holders.is_empty()
                        && !r.abandoned
                        && matches!(
                            r.state,
                            ResourceState::SafeToReclaim
                                | ResourceState::Reclaimed
                                | ResourceState::Allocated
                        )
                })
                .map(|(id, _)| *id)
                .take(excess)
                .collect();
            for id in removable {
                self.resources.remove(&id);
            }
        }
        if self.fences.len() > MAX_FENCES {
            let excess = self.fences.len() - MAX_FENCES;
            let removable: Vec<FenceKey> = self
                .fences
                .iter()
                .filter(|(_, r)| r.waiters.is_empty() && r.failed.is_none())
                .map(|(id, _)| *id)
                .take(excess)
                .collect();
            for key in removable {
                self.fences.remove(&key);
            }
        }
    }

    fn fence_wait(
        &mut self,
        fence: FenceKey,
        expected: u64,
        queue: Option<QueueId>,
        consumer: Option<SubmissionId>,
        now: u64,
    ) -> WaitOutcome {
        let rec = self.fences.entry(fence).or_default();
        if let Some(f) = &rec.failed {
            return WaitOutcome::Failed(f.message.clone());
        }
        if rec.completed >= expected {
            return WaitOutcome::Reached(rec.completed);
        }
        if !rec
            .waiters
            .iter()
            .any(|w| w.expected == expected && w.queue == queue && w.submission == consumer)
        {
            rec.waiters.push(FenceWaiter {
                expected,
                queue,
                submission: consumer,
                since_ms: now,
            });
        }
        if let Some(consumer) = consumer {
            if let Some(rec) = self.live.get_mut(&consumer) {
                if rec.dep_wait_since_ms.is_none() {
                    rec.dep_wait_since_ms = Some(now);
                }
                rec.updated_ms = now;
            }
            self.refresh_resources_for(consumer, now);
        }
        WaitOutcome::Pending
    }
}

/// Keep only the most recent producer entries per fence; a long-running
/// fence must not grow the tracker without bound.
fn remember_producer(rec: &mut FenceRecord, value: u64, id: SubmissionId) {
    rec.producers.insert(value, id);
    while rec.producers.len() > 64 {
        let Some(oldest) = rec.producers.keys().next().copied() else {
            break;
        };
        rec.producers.remove(&oldest);
    }
}

/// Remember which queue will signal a fence value. One shared fence can
/// carry values from several queues; a queue stall must only fail waiters
/// whose value that queue actually produces.
fn remember_producer_queue(rec: &mut FenceRecord, value: u64, queue: QueueId) {
    rec.producer_queues.insert(value, queue);
    while rec.producer_queues.len() > 64 {
        let Some(oldest) = rec.producer_queues.keys().next().copied() else {
            break;
        };
        rec.producer_queues.remove(&oldest);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> SyncConfig {
        SyncConfig {
            soft_timeout_ms: 100,
            hard_timeout_ms: 300,
            poll_ms: 5,
            history_limit: 8,
            failed_limit: 4,
            event_limit: 32,
            throttle_ms: 50,
            max_events_per_key: 2,
        }
    }

    fn tracker() -> Tracker {
        Tracker::with_config(0, config())
    }

    fn to_queued(t: &Tracker, id: SubmissionId) {
        t.transition(id, SubmissionState::Recorded).unwrap();
        t.transition(id, SubmissionState::Queued).unwrap();
    }

    fn submitted(t: &Tracker, id: SubmissionId, fence: FenceKey, expected: u64) {
        to_queued(t, id);
        t.submit_with_fence(id, fence, expected).unwrap();
    }

    #[test]
    fn normal_queue_execution_completes_and_releases_resources() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let id = t.create(q, &[], &[1]).unwrap();
        assert_eq!(t.info(id).unwrap().state, SubmissionState::Created);
        assert_eq!(t.resource_state(1), Some(ResourceState::Allocated));
        assert_eq!(
            t.reclaim_resource(1),
            Err(ReclaimError::StillReferenced(id))
        );
        t.transition(id, SubmissionState::Recorded).unwrap();
        t.transition(id, SubmissionState::Queued).unwrap();
        assert_eq!(t.resource_state(1), Some(ResourceState::Queued));
        let f = FenceKey(1);
        t.submit_with_fence(id, f, 1).unwrap();
        assert_eq!(t.info(id).unwrap().state, SubmissionState::Submitted);
        assert_eq!(t.resource_state(1), Some(ResourceState::Executing));
        let out = t.fence_signal(f, 1, Some(id), Some(q));
        assert_eq!(
            out,
            SignalOutcome::Advanced {
                previous: 0,
                value: 1
            }
        );
        t.complete(id).unwrap();
        assert_eq!(t.outcome(id), Some(Outcome::Completed));
        assert_eq!(t.resource_state(1), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.reclaim_resource(1), Ok(()));
        assert_eq!(t.resource_state(1), Some(ResourceState::Reclaimed));
        let s = t.stats_snapshot();
        assert_eq!((s.0, s.1, s.2, s.3), (1, 1, 0, 0));
        assert_eq!(t.live_count(), 0);
    }

    #[test]
    fn multiple_queues_execute_and_track_independently() {
        let t = tracker();
        let direct = t.register_queue(QueueKind::Direct);
        let compute = t.register_queue(QueueKind::Compute);
        let copy = t.register_queue(QueueKind::Copy);
        let a = t.create(direct, &[], &[10]).unwrap();
        let b = t.create(compute, &[], &[11]).unwrap();
        let c = t.create(copy, &[], &[12]).unwrap();
        submitted(&t, a, FenceKey(1), 1);
        submitted(&t, b, FenceKey(2), 1);
        submitted(&t, c, FenceKey(3), 1);
        assert_eq!(t.live_count(), 3);
        for (id, f) in [(a, FenceKey(1)), (b, FenceKey(2)), (c, FenceKey(3))] {
            t.fence_signal(f, 1, Some(id), None);
            t.complete(id).unwrap();
        }
        assert_eq!(t.live_count(), 0);
        for r in [10, 11, 12] {
            assert_eq!(t.reclaim_resource(r), Ok(()));
        }
        assert_eq!(t.stats_snapshot().1, 3);
    }

    #[test]
    fn cross_queue_dependencies_block_until_the_producer_fence_signals() {
        let t = tracker();
        let graphics = t.register_queue(QueueKind::Direct);
        let compute = t.register_queue(QueueKind::Compute);
        let f = FenceKey(0x40);
        let producer = t.create(graphics, &[], &[]).unwrap();
        submitted(&t, producer, f, 1);
        let consumer = t.create(compute, &[producer], &[]).unwrap();
        to_queued(&t, consumer);
        assert_eq!(
            t.submit_with_fence(consumer, FenceKey(0x50), 1),
            Err(TransitionError::DependenciesPending(vec![producer]))
        );
        assert_eq!(
            t.fence_wait(f, 1, Some(compute), None),
            WaitOutcome::Pending
        );
        assert!(
            t.diagnose(&config())
                .iter()
                .any(|f| matches!(f, Finding::StalledQueue { queue, .. } if *queue == compute))
                == false
        );
        let snap = t.crash_snapshot("Normal");
        assert!(snap.contains("cross_queue_dependencies"));
        assert!(snap.contains(&format!("producer=#{producer}")));
        let out = t.fence_signal(f, 1, Some(producer), Some(graphics));
        assert_eq!(
            out,
            SignalOutcome::Advanced {
                previous: 0,
                value: 1
            }
        );
        assert_eq!(
            t.fence_wait(f, 1, Some(compute), Some(consumer)),
            WaitOutcome::Reached(1)
        );
        t.complete(producer).unwrap();
        t.submit_with_fence(consumer, FenceKey(0x50), 1).unwrap();
        t.complete(consumer).unwrap();
        assert_eq!(t.live_count(), 0);
    }

    #[test]
    fn fence_signal_and_wait_follow_monotonic_values() {
        let t = tracker();
        let f = FenceKey(7);
        assert_eq!(
            t.fence_signal(f, 3, None, None),
            SignalOutcome::Advanced {
                previous: 0,
                value: 3
            }
        );
        assert_eq!(t.fence_completed(f), 3);
        assert_eq!(t.fence_wait(f, 3, None, None), WaitOutcome::Reached(3));
        assert_eq!(t.wait_for_fence(f, 3, 10), WaitBlocking::Reached(3));
        assert_eq!(
            t.wait_for_fence(f, 5, 1),
            WaitBlocking::TimedOut {
                current: 3,
                expected: 5
            }
        );
        assert_eq!(t.fence_wait(f, 5, None, None), WaitOutcome::Pending);
        assert_eq!(
            t.fence_signal(f, 5, None, None),
            SignalOutcome::Advanced {
                previous: 3,
                value: 5
            }
        );
        assert_eq!(t.wait_for_fence(f, 5, 10), WaitBlocking::Reached(5));
        assert_eq!(t.fence_completed(f), 5);
    }

    #[test]
    fn duplicate_and_stale_fence_signals_are_handled_without_regression() {
        let t = tracker();
        let f = FenceKey(9);
        assert_eq!(
            t.fence_signal(f, 5, None, None),
            SignalOutcome::Advanced {
                previous: 0,
                value: 5
            }
        );
        assert_eq!(
            t.fence_signal(f, 5, None, None),
            SignalOutcome::Duplicate { value: 5 }
        );
        assert_eq!(
            t.fence_signal(f, 4, None, None),
            SignalOutcome::Stale {
                current: 5,
                attempted: 4
            }
        );
        assert_eq!(
            t.fence_signal(f, 3, None, None),
            SignalOutcome::Stale {
                current: 5,
                attempted: 3
            }
        );
        assert_eq!(
            t.fence_completed(f),
            5,
            "stale signals never regress the fence"
        );
        let s = t.stats_snapshot();
        assert_eq!(s.4, 1); // advanced signals
        assert_eq!(s.5, 1); // duplicate
        assert_eq!(s.6, 2); // stale
        let findings = t.diagnose(&config());
        assert!(findings.iter().any(
            |x| matches!(x, Finding::DuplicateFenceSignal { fence, count: 1 } if *fence == f)
        ));
        assert!(findings.iter().any(|x| matches!(x, Finding::StaleFenceSignal { fence, current: 5, attempted: 3 } if *fence == f)));
        assert_eq!(
            t.fence_signal(f, 6, None, None),
            SignalOutcome::Advanced {
                previous: 5,
                value: 6
            }
        );
    }

    #[test]
    fn failed_submission_propagates_to_dependents_and_fence_waiters() {
        let t = tracker();
        let q1 = t.register_queue(QueueKind::Direct);
        let q2 = t.register_queue(QueueKind::Compute);
        let f = FenceKey(0x60);
        let metal = MetalErrorInfo {
            command_buffer_status: Some("error".to_owned()),
            completion_status: Some("failed".to_owned()),
            domain: Some("MTL4CommandQueueErrorDomain".to_owned()),
            code: Some(3),
            description: Some("Insufficient Memory".to_owned()),
        };
        let producer = t.create(q1, &[], &[77]).unwrap();
        submitted(&t, producer, f, 1);
        let consumer = t.create(q2, &[producer], &[77]).unwrap();
        assert_eq!(
            t.fence_wait(f, 1, Some(q2), Some(consumer)),
            WaitOutcome::Pending
        );
        let report = t.fail(
            producer,
            Failure::submission_with_metal("Metal submission failed", metal.clone()),
        );
        assert!(report.failed.contains(&producer));
        assert!(report.failed.contains(&consumer));
        assert!(report.failed_fences.contains(&f));
        assert_eq!(
            t.outcome(producer),
            Some(Outcome::Failed(Failure::submission_with_metal(
                "Metal submission failed",
                metal.clone()
            )))
        );
        match t.outcome(consumer) {
            Some(Outcome::Failed(failure)) => {
                assert_eq!(failure.kind, FailureKind::DependencyFailed);
                assert!(failure.message.contains(&producer.to_string()));
            }
            other => panic!("consumer outcome {other:?}"),
        }
        assert_eq!(
            t.fence_completed(f),
            0,
            "failure is not successful completion"
        );
        assert_eq!(
            t.wait_for_fence(f, 1, 10),
            WaitBlocking::Failed("Metal submission failed".to_owned())
        );
        assert!(matches!(
            t.fence_signal(f, 1, None, None),
            SignalOutcome::Rejected { .. }
        ));
        assert_eq!(t.resource_state(77), Some(ResourceState::Abandoned));
        assert_eq!(
            t.reclaim_resource(77),
            Err(ReclaimError::UnconfirmedOwnership)
        );
        assert!(
            t.queue_stalled(q2),
            "a queue waiting on the failed fence is stalled"
        );
        assert_eq!(t.create(q2, &[], &[]), Err(CreateError::QueueStalled(q2)));
        let snap = t.crash_snapshot("Elevated");
        assert!(snap.contains("MTL4CommandQueueErrorDomain"));
        assert!(snap.contains("code=3"));
        assert!(snap.contains("Insufficient Memory"));
    }


    #[test]
    fn queue_stall_uses_the_producer_of_each_fence_value() {
        let t = tracker();
        let q1 = t.register_queue(QueueKind::Direct);
        let q2 = t.register_queue(QueueKind::Compute);
        let f = FenceKey(0x93);
        // Two queues share one fence: q1 will signal value 1, q2 value 2.
        t.fence_producer(f, q1, 1, None);
        t.fence_producer(f, q2, 2, None);
        assert_eq!(t.fence_wait(f, 1, None, None), WaitOutcome::Pending);
        // Stall q2 first. It did not produce the awaited value 1, so the
        // waiter on f must stay pending at this point.
        let h = FenceKey(0x94);
        let wait_q2 = t.create(q2, &[], &[]).unwrap();
        to_queued(&t, wait_q2);
        assert_eq!(
            t.fence_wait(h, 1, Some(q2), Some(wait_q2)),
            WaitOutcome::Pending
        );
        t.advance(450);
        let report = t.evaluate_timeouts(&config());
        assert!(report.stalled_queues.contains(&q2), "report: {report:?}");
        assert!(
            !report.failed_fences.contains(&f),
            "q2 only produces f@2; f@1 must not be failed: {report:?}"
        );
        let snap = t.crash_snapshot("Normal");
        assert!(snap.contains("producer_q=1:q"), "{snap}");
        assert!(matches!(t.fence_wait(f, 1, None, None), WaitOutcome::Pending));
        // Now stall q1, the actual producer of value 1. The waiter fails.
        let g = FenceKey(0x95);
        let wait_q1 = t.create(q1, &[], &[]).unwrap();
        to_queued(&t, wait_q1);
        assert_eq!(
            t.fence_wait(g, 1, Some(q1), Some(wait_q1)),
            WaitOutcome::Pending
        );
        t.advance(900);
        let report = t.evaluate_timeouts(&config());
        assert!(report.stalled_queues.contains(&q1), "report: {report:?}");
        assert!(report.failed_fences.contains(&f), "report: {report:?}");
        assert_eq!(t.fence_completed(f), 0);
        assert!(matches!(t.wait_for_fence(f, 1, 10), WaitBlocking::Failed(_)));
    }

    /// Long-duration bookkeeping stress: 2,000 submissions and two shared
    /// fences across two queues complete in order with no live work left and
    /// bounded per-fence history. This is a synthetic tracker test, not a
    /// Metal hardware soak.
    #[test]
    fn long_duration_submission_fencing_is_bounded() {
        let t = tracker();
        let q1 = t.register_queue(QueueKind::Direct);
        let q2 = t.register_queue(QueueKind::Compute);
        let (f1, f2) = (FenceKey(0x501), FenceKey(0x502));
        let (mut c1, mut c2) = (0u64, 0u64);
        for i in 1..=2000u64 {
            let (q, f, completed) = if i % 2 == 1 {
                c1 += 1;
                (q1, f1, &mut c1)
            } else {
                c2 += 1;
                (q2, f2, &mut c2)
            };
            let id = t.create(q, &[], &[]).unwrap();
            submitted(&t, id, f, *completed);
            let out = t.fence_signal(f, *completed, Some(id), Some(q));
            assert_eq!(
                out,
                SignalOutcome::Advanced {
                    previous: *completed - 1,
                    value: *completed
                }
            );
            t.complete(id).unwrap();
            assert_eq!(t.live_count(), 0);
            t.advance(i * 10);
        }
        assert_eq!(t.fence_completed(f1), 1000);
        assert_eq!(t.fence_completed(f2), 1000);
        assert_eq!(t.stats_snapshot().1, 2000);
        assert!(t.diagnose(&config()).is_empty());
        let snap = t.crash_snapshot("Normal");
        assert!(snap.len() <= 8192, "snapshot bounded: {}", snap.len());
        assert!(snap.contains("live=0"), "{snap}");
    }

    #[test]
    fn unsignaled_fence_is_detected_with_oldest_waiter_age() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let f = FenceKey(0x70);
        assert_eq!(t.fence_wait(f, 7, Some(q), None), WaitOutcome::Pending);
        t.advance(500);
        let findings = t.diagnose(&config());
        assert!(findings.iter().any(|x| matches!(
            x,
            Finding::UnsignaledFence { fence, expected: 7, observed: 0, waiters: 1, oldest_wait_ms: 500 } if *fence == f
        )), "findings: {findings:?}");
        assert_eq!(
            t.wait_for_fence(f, 7, 5),
            WaitBlocking::TimedOut {
                current: 0,
                expected: 7
            }
        );
        assert_eq!(t.fence_completed(f), 0);
    }

    #[test]
    fn dependency_cycles_and_missing_producers_are_detected() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let a = t.create(q, &[], &[]).unwrap();
        let b = t.create(q, &[a], &[]).unwrap();
        let err = t.add_dependency(a, b).unwrap_err();
        match err {
            CreateError::DependencyCycle(path) => {
                assert_eq!(path.first(), Some(&a));
                assert_eq!(path.last(), Some(&a));
                assert!(path.contains(&b));
            }
            other => panic!("expected cycle, got {other:?}"),
        }
        assert!(matches!(
            t.add_dependency(a, a),
            Err(CreateError::DependencyCycle(_))
        ));
        assert_eq!(
            t.create(q, &[999], &[]),
            Err(CreateError::MissingProducer {
                dependency: 999,
                queue: q
            })
        );
        let findings = t.diagnose(&config());
        assert!(
            findings
                .iter()
                .any(|x| matches!(x, Finding::DependencyCycle { .. }))
        );
        assert!(findings.iter().any(|x| matches!(
            x,
            Finding::MissingProducer {
                dependency: 999,
                ..
            }
        )));
        // Graph unchanged by rejected edges.
        assert_eq!(t.info(a).unwrap().deps, Vec::<SubmissionId>::new());
        assert_eq!(t.info(b).unwrap().deps, vec![a]);
    }

    #[test]
    fn queue_timeout_is_detected_soft_then_hard_with_stalled_queue() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Compute);
        let f = FenceKey(0x80);
        let waiting = t.create(q, &[], &[]).unwrap();
        to_queued(&t, waiting);
        assert_eq!(
            t.fence_wait(f, 1, Some(q), Some(waiting)),
            WaitOutcome::Pending
        );
        t.advance(150);
        let soft = t.evaluate_timeouts(&config());
        assert!(soft.slow.contains(&waiting));
        assert!(soft.timed_out.is_empty());
        assert!(!t.queue_stalled(q));
        t.advance(450);
        let hard = t.evaluate_timeouts(&config());
        assert!(hard.timed_out.contains(&waiting), "report: {hard:?}");
        assert!(hard.stalled_queues.contains(&q));
        assert!(matches!(t.outcome(waiting), Some(Outcome::TimedOut(_))));
        assert_eq!(t.info(waiting).unwrap().state, SubmissionState::TimedOut);
        assert!(t.queue_stalled(q));
        assert_eq!(t.create(q, &[], &[]), Err(CreateError::QueueStalled(q)));
        assert!(matches!(
            t.wait_for_fence(f, 1, 10),
            WaitBlocking::Failed(_)
        ));
        let s = t.stats_snapshot();
        assert_eq!(s.3, 1);
        assert!(
            t.recovery_history()
                .iter()
                .any(|r| r.level == RecoveryLevel::Queue)
        );
        assert_eq!(
            t.evaluate_timeouts(&config()).timed_out.len(),
            0,
            "timeout is reported once"
        );
    }

    #[test]
    fn fence_waiter_hard_timeout_stalls_queue_without_completing_fence() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Copy);
        let f = FenceKey(0x8f);
        assert_eq!(t.fence_wait(f, 7, Some(q), None), WaitOutcome::Pending);
        t.advance(150);
        let soft = t.evaluate_timeouts(&config());
        assert!(soft.stalled_queues.is_empty());
        assert!(!t.queue_stalled(q));
        t.advance(450);
        let hard = t.evaluate_timeouts(&config());
        assert!(hard.stalled_queues.contains(&q), "report: {hard:?}");
        assert!(hard.failed_fences.contains(&f), "report: {hard:?}");
        assert!(t.queue_stalled(q));
        assert_eq!(t.fence_completed(f), 0, "failure never advances completion");
        assert!(matches!(
            t.wait_for_fence(f, 7, 10),
            WaitBlocking::Failed(_)
        ));
        assert!(matches!(
            t.fence_wait(f, 7, None, None),
            WaitOutcome::Failed(_)
        ));
    }

    #[test]
    fn execution_only_slow_work_is_not_force_failed_by_timeout() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let f = FenceKey(0x81);
        let long = t.create(q, &[], &[]).unwrap();
        submitted(&t, long, f, 1);
        t.advance(10_000);
        let report = t.evaluate_timeouts(&config());
        assert!(
            report.timed_out.is_empty(),
            "legit long execution is not a failure"
        );
        assert_eq!(t.info(long).unwrap().state, SubmissionState::Submitted);
        t.complete(long).unwrap();
        t.fence_signal(f, 1, Some(long), Some(q));
    }

    #[test]
    fn resource_lifetime_is_safe_on_completion_failure_and_cancel() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let q2 = t.register_queue(QueueKind::Compute);
        // Submitted then failed: ownership unknown, never reclaimed.
        let a = t.create(q, &[], &[1]).unwrap();
        submitted(&t, a, FenceKey(1), 1);
        assert_eq!(t.reclaim_resource(1), Err(ReclaimError::StillReferenced(a)));
        t.fail(a, Failure::submission("command buffer error"));
        assert_eq!(t.resource_state(1), Some(ResourceState::Abandoned));
        assert_eq!(
            t.reclaim_resource(1),
            Err(ReclaimError::UnconfirmedOwnership)
        );
        // Failed before submission: GPU ownership known to have ended.
        let b = t.create(q2, &[], &[2]).unwrap();
        t.transition(b, SubmissionState::Recorded).unwrap();
        t.fail(b, Failure::submission("encoding failed"));
        assert_eq!(t.resource_state(2), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.reclaim_resource(2), Ok(()));
        // Cancelled queued work.
        let c = t.create(q2, &[], &[3]).unwrap();
        to_queued(&t, c);
        t.cancel(c, "cancelled before submit");
        assert_eq!(t.resource_state(3), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.reclaim_resource(3), Ok(()));
        // Timeout does not by itself free a resource whose GPU ownership is unknown.
        let d = t.create(q, &[], &[4]).unwrap();
        submitted(&t, d, FenceKey(2), 1);
        assert_eq!(
            t.fence_wait(FenceKey(2), 1, Some(q), Some(d)),
            WaitOutcome::Pending
        );
        t.advance(1000);
        let _ = t.evaluate_timeouts(&config());
        assert_eq!(t.resource_state(4), Some(ResourceState::Abandoned));
        assert_eq!(
            t.reclaim_resource(4),
            Err(ReclaimError::UnconfirmedOwnership)
        );
    }

    #[test]
    fn split_submissions_keep_part_order_and_shared_resource_lifetime() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let p1 = t.create(q, &[], &[50]).unwrap();
        let p2 = t.create(q, &[p1], &[50]).unwrap();
        let p3 = t.create(q, &[p2], &[50]).unwrap();
        to_queued(&t, p2);
        to_queued(&t, p3);
        submitted(&t, p1, FenceKey(1), 1);
        assert_eq!(
            t.submit_with_fence(p2, FenceKey(2), 1),
            Err(TransitionError::DependenciesPending(vec![p1]))
        );
        t.fence_signal(FenceKey(1), 1, Some(p1), Some(q));
        t.complete(p1).unwrap();
        // p1 released its hold, but p2 and p3 still own the resource.
        assert_ne!(t.resource_state(50), Some(ResourceState::SafeToReclaim));
        assert_eq!(
            t.reclaim_resource(50),
            Err(ReclaimError::StillReferenced(p2))
        );
        t.submit_with_fence(p2, FenceKey(2), 1).unwrap();
        t.fence_signal(FenceKey(2), 1, Some(p2), Some(q));
        t.complete(p2).unwrap();
        t.submit_with_fence(p3, FenceKey(3), 1).unwrap();
        t.fence_signal(FenceKey(3), 1, Some(p3), Some(q));
        t.complete(p3).unwrap();
        assert_eq!(t.outcome(p1), Some(Outcome::Completed));
        assert_eq!(t.outcome(p2), Some(Outcome::Completed));
        assert_eq!(t.outcome(p3), Some(Outcome::Completed));
        assert_eq!(t.resource_state(50), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.reclaim_resource(50), Ok(()));
    }

    #[test]
    fn device_failure_marks_unavailable_resolves_waiters_and_never_pretends_recovery() {
        let t = tracker();
        let q1 = t.register_queue(QueueKind::Direct);
        let q2 = t.register_queue(QueueKind::Compute);
        let f = FenceKey(0x90);
        let a = t.create(q1, &[], &[90]).unwrap();
        submitted(&t, a, f, 1);
        let b = t.create(q2, &[a], &[91]).unwrap();
        let report = t.device_lost("Metal device removed");
        assert!(report.failed.contains(&a));
        assert!(report.failed.contains(&b));
        assert!(report.failed_fences.contains(&f));
        assert_eq!(
            t.device_lost_reason().as_deref(),
            Some("Metal device removed")
        );
        assert!(matches!(
            t.create(q1, &[], &[]),
            Err(CreateError::DeviceLost(_))
        ));
        assert!(!t.resume_queue(q1), "a lost device cannot be resumed");
        assert!(matches!(
            t.wait_for_fence(f, 1, 10),
            WaitBlocking::Failed(_)
        ));
        assert_eq!(t.resource_state(90), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.reclaim_resource(90), Ok(()));
        assert!(t.device_lost("second report").failed.is_empty());
        assert!(
            t.recovery_history()
                .iter()
                .any(|r| r.level == RecoveryLevel::Device)
        );
    }

    #[test]
    fn runtime_shutdown_resolves_all_waiters_without_blocking() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let f = FenceKey(0xa0);
        let a = t.create(q, &[], &[100]).unwrap();
        to_queued(&t, a);
        assert_eq!(t.fence_wait(f, 1, Some(q), Some(a)), WaitOutcome::Pending);
        let started = Instant::now();
        let report = t.shutdown("runtime exit");
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert!(report.failed.contains(&a));
        assert_eq!(t.live_count(), 0);
        assert!(matches!(
            t.wait_for_fence(f, 1, 1000),
            WaitBlocking::Failed(_)
        ));
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        assert_eq!(t.resource_state(100), Some(ResourceState::SafeToReclaim));
        assert_eq!(t.create(q, &[], &[]), Err(CreateError::QueueStalled(q)));
        assert!(
            t.recovery_history()
                .iter()
                .any(|r| r.level == RecoveryLevel::Runtime)
        );
    }

    #[test]
    fn diagnostics_are_throttled_and_all_history_is_bounded() {
        let t = tracker();
        for _ in 0..20 {
            t.create_error(CreateError::MissingProducer {
                dependency: 5,
                queue: 0,
            });
        }
        let events = t.events();
        assert_eq!(
            events.len(),
            2,
            "only max_events_per_key emitted in one interval"
        );
        assert!(events.iter().all(|e| e.kind == EventKind::MissingProducer));
        assert_eq!(t.stats_snapshot().9, 18);
        t.advance(60);
        t.create_error(CreateError::MissingProducer {
            dependency: 5,
            queue: 0,
        });
        assert_eq!(t.events().len(), 3, "a new interval emits again");
        let q = t.register_queue(QueueKind::Direct);
        for i in 0..100 {
            t.advance(10 + i as u64);
            t.create_error(CreateError::MissingProducer {
                dependency: 100 + i,
                queue: q,
            });
        }
        assert!(t.events().len() <= config().event_limit);
        assert!(t.crash_snapshot("Critical").len() <= SNAPSHOT_MAX);
        assert!(t.crash_snapshot("Critical").contains("pressure=Critical"));
    }

    #[test]
    fn crash_snapshot_is_bounded_with_large_metal_description() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Copy);
        let f = FenceKey(0xb0);
        let a = t.create(q, &[], &[1]).unwrap();
        submitted(&t, a, f, 1);
        let metal = MetalErrorInfo {
            command_buffer_status: Some("error".to_owned()),
            domain: Some("MTL4CommandQueueErrorDomain".to_owned()),
            code: Some(3),
            description: Some("x".repeat(20_000)),
            completion_status: None,
        };
        t.fail(a, Failure::submission_with_metal("Metal OOM", metal));
        let snap = t.crash_snapshot("Critical");
        assert!(snap.len() <= SNAPSHOT_MAX, "snapshot length {}", snap.len());
        assert!(snap.starts_with("=== GPU SYNC SNAPSHOT"));
        assert!(snap.contains("last_failed"), "snapshot: {snap}");
        assert!(snap.contains("Metal OOM"));
    }

    #[test]
    fn invalid_transitions_are_rejected_and_terminals_bounded() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let id = t.create(q, &[], &[]).unwrap();
        assert_eq!(
            t.transition(id, SubmissionState::Completed),
            Err(TransitionError::InvalidTransition {
                submission: id,
                from: SubmissionState::Created,
                to: SubmissionState::Completed
            })
        );
        assert_eq!(t.info(id).unwrap().state, SubmissionState::Created);
        to_queued(&t, id);
        t.submit_with_fence(id, FenceKey(1), 1).unwrap();
        assert!(matches!(
            t.submit_with_fence(id, FenceKey(1), 1),
            Err(TransitionError::InvalidTransition {
                from: SubmissionState::Submitted,
                to: SubmissionState::Submitted,
                ..
            })
        ));
        t.complete(id).unwrap();
        assert_eq!(
            t.transition(id, SubmissionState::Completed),
            Err(TransitionError::UnknownSubmission(id))
        );
        assert_eq!(
            t.transition(999, SubmissionState::Completed),
            Err(TransitionError::UnknownSubmission(999))
        );
        assert!(
            t.events()
                .iter()
                .any(|e| e.kind == EventKind::InvalidTransition)
        );
        for i in 0..30 {
            t.advance(1000 + i);
            let n = t.create(q, &[], &[]).unwrap();
            t.transition(n, SubmissionState::Recorded).unwrap();
            t.fail(n, Failure::submission("test failure"));
        }
        // Only the configured bounded history is retained.
        assert!(t.info(1).is_none());
        let snap = t.crash_snapshot("Normal");
        assert!(snap.len() <= SNAPSHOT_MAX);
        assert_eq!(t.live_count(), 0);
    }

    #[test]
    fn mask_and_note_progress_keep_waits_observable() {
        let t = tracker();
        let q = t.register_queue(QueueKind::Direct);
        let f = FenceKey(0xc0);
        let id = t.create(q, &[], &[]).unwrap();
        submitted(&t, id, f, 1);
        let before = t.info(id).unwrap().updated_ms;
        t.advance(25);
        t.note_progress(id).unwrap();
        let info = t.info(id).unwrap();
        assert!(info.updated_ms >= before);
        assert_eq!(info.state, SubmissionState::Submitted);
        t.advance(1000);
        let findings = t.diagnose(&config());
        assert!(
            findings.iter().any(
                |x| matches!(x, Finding::SlowSubmission { submission, .. } if *submission == id)
            )
        );
    }

    #[test]
    fn tracking_overhead_is_bounded_in_time_and_memory() {
        let t = Tracker::new(0);
        let q = t.register_queue(QueueKind::Direct);
        let f = FenceKey(0xd0);
        let started = Instant::now();
        for i in 1..=20_000u64 {
            let id = t.create(q, &[], &[i % 64 + 1]).unwrap();
            t.transition(id, SubmissionState::Recorded).unwrap();
            t.transition(id, SubmissionState::Queued).unwrap();
            t.submit_with_fence(id, f, i).unwrap();
            let _ = t.fence_signal(f, i, Some(id), Some(q));
            t.complete(id).unwrap();
        }
        let elapsed = started.elapsed();
        eprintln!(
            "sync tracker: 20000 submissions in {:.2} ms ({:.2} us each)",
            elapsed.as_secs_f64() * 1e3,
            elapsed.as_micros() as f64 / 20_000.0
        );
        assert_eq!(t.live_count(), 0);
        assert_eq!(t.stats_snapshot().1, 20_000);
        assert!(t.events().len() <= SyncConfig::default().event_limit);
        assert!(t.crash_snapshot("Normal").len() <= SNAPSHOT_MAX);
        assert!(elapsed < std::time::Duration::from_secs(30));
    }
}

static GLOBAL: OnceLock<Tracker> = OnceLock::new();

/// Milliseconds from a monotonic process epoch.
pub fn monotonic_ms() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}

pub(crate) fn tracker() -> &'static Tracker {
    GLOBAL.get_or_init(|| Tracker::with_config(monotonic_ms(), SyncConfig::from_env()))
}

pub(crate) fn tick() -> u64 {
    let now = monotonic_ms();
    tracker().advance(now)
}

pub(crate) fn forget_fence(fence: FenceKey) {
    tracker().forget_fence(fence);
}

pub(crate) fn config() -> SyncConfig {
    static CONFIG: OnceLock<SyncConfig> = OnceLock::new();
    *CONFIG.get_or_init(SyncConfig::from_env)
}

pub(crate) fn register_queue(kind: QueueKind) -> QueueId {
    tracker().register_queue(kind)
}

pub(crate) fn create_submission(
    queue: QueueId,
    deps: &[SubmissionId],
    resources: &[ResourceId],
) -> Result<SubmissionId, CreateError> {
    tick();
    tracker().create(queue, deps, resources)
}

pub(crate) fn transition(id: SubmissionId, to: SubmissionState) -> Result<(), TransitionError> {
    tick();
    tracker().transition(id, to)
}

pub(crate) fn fence_signal(
    fence: FenceKey,
    value: u64,
    producer: Option<SubmissionId>,
    queue: Option<QueueId>,
) -> SignalOutcome {
    tick();
    tracker().fence_signal(fence, value, producer, queue)
}

pub(crate) fn fence_wait(
    fence: FenceKey,
    expected: u64,
    queue: Option<QueueId>,
    consumer: Option<SubmissionId>,
) -> WaitOutcome {
    tick();
    tracker().fence_wait(fence, expected, queue, consumer)
}

pub(crate) fn fence_failure(fence: FenceKey) -> Option<String> {
    let inner = tracker().lock();
    inner
        .fences
        .get(&fence)
        .and_then(|f| f.failed.as_ref().map(|x| x.message.clone()))
}

pub(crate) fn queue_wait(queue: QueueId, fence: FenceKey, expected: u64) -> WaitOutcome {
    tick();
    tracker().fence_wait(fence, expected, Some(queue), None)
}

pub(crate) fn note_fence_producer(
    fence: FenceKey,
    queue: QueueId,
    value: u64,
    producer: Option<SubmissionId>,
) {
    tracker().fence_producer(fence, queue, value, producer);
}

pub(crate) fn queue_failed(queue: QueueId) -> bool {
    tracker().queue_stalled(queue)
}

pub(crate) fn device_lost(reason: &str) -> RecoveryReport {
    tick();
    tracker().device_lost(reason)
}

pub(crate) fn device_is_lost() -> bool {
    tracker().device_lost_reason().is_some()
}

pub(crate) fn mark_device_lost(reason: &str) -> String {
    tick();
    let report = tracker().device_lost(reason);
    format!(
        "device lost; {} submissions failed, {} fences failed, {} resources releasable",
        report.failed.len(),
        report.failed_fences.len(),
        report.resources_released
    )
}

pub(crate) fn note_wait_slow(fence: FenceKey, expected: u64, elapsed_ms: u64) {
    let now = tick();
    let cfg = config();
    tracker().lock().note(
        now,
        Severity::Warn,
        EventKind::SubmissionSlow,
        format!("host wait for fence {:#x}@{} reached {elapsed_ms} ms (soft {} ms, hard {} ms); device-health checks continue", fence.0, expected, cfg.soft_timeout_ms, cfg.hard_timeout_ms),
        None,
        None,
        Some(fence),
    );
}

pub(crate) fn crash_snapshot(memory_pressure: &str) -> String {
    tick();
    tracker().crash_snapshot(memory_pressure)
}
