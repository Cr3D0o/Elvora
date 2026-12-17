//! Fixed-size parallel translation pool (Part 7).
//!
//! Only translation is parallel. Guest planning stays on the owning engine thread because
//! [`crate::Memory`] is not required to be `Send` or `Sync`. A worker receives an immutable owned
//! instruction vector, translates it with the same Part 3 API as the sequential path, and returns
//! an owned [`TranslatedBlock`]. Workers never touch an engine, a persistent cache or executable
//! memory.
//!
//! The pool is bounded and reusable. A batch submits one job per contiguous chunk of blocks, waits
//! for every result and returns translations in input order. Queue capacity counts chunks, not
//! blocks; a chunk contains one or more blocks. Worker count and queue size are bounded so the pool
//! does not create a new thread per block and does not oversubscribe the host by default.

use super::error::JitError;
use crate::arm64::{
    translate_with_options, OptimizationLevel, OptimizationOptions, TranslatedBlock,
};
use crate::x86::Instruction;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const RESULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Bounds for a [`TranslationPool`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranslationPoolConfig {
    /// Requested workers. Zero selects the default: up to four workers, leaving one logical CPU
    /// for the game when more than one is available. The pool clamps the request to the host's
    /// available parallelism.
    pub workers: usize,
    /// Maximum queued chunks. Zero selects `workers * 4` chunks.
    pub queue_capacity: usize,
}

/// Cumulative pool activity. Block counters count translated blocks, not queue chunks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TranslationPoolStats {
    pub workers: usize,
    pub batches: u64,
    pub blocks_submitted: u64,
    pub blocks_completed: u64,
    pub blocks_failed: u64,
    pub blocks_cancelled: u64,
}

struct Job {
    /// Index of the first block in this chunk. Chunks are contiguous and ordered.
    start: usize,
    blocks: Vec<Vec<Instruction>>,
    level: OptimizationLevel,
    result: mpsc::Sender<(usize, Result<Vec<TranslatedBlock>, JitError>)>,
}

struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    available: Condvar,
    space: Condvar,
    shutdown: AtomicBool,
}

struct PoolInner {
    queue: Queue,
    capacity: usize,
    batches: AtomicU64,
    submitted: AtomicU64,
    completed: AtomicU64,
    failed: AtomicU64,
    cancelled: AtomicU64,
}

/// A reusable fixed-size translation worker pool.
///
/// Drop the pool to stop and join every worker. Do not drop it while a batch is still running:
/// the borrow checker prevents that for a direct `&pool` call. A batch that times out returns an
/// error instead of waiting forever for a stopped worker.
pub struct TranslationPool {
    inner: Arc<PoolInner>,
    workers: Vec<JoinHandle<()>>,
    worker_count: usize,
}

impl TranslationPool {
    /// Create a pool with an explicit worker request. Zero selects the default policy.
    pub fn new(workers: usize) -> Result<Self, JitError> {
        Self::with_config(TranslationPoolConfig {
            workers,
            queue_capacity: 0,
        })
    }

    /// Create a pool with explicit bounds. The request is clamped to available parallelism.
    pub fn with_config(config: TranslationPoolConfig) -> Result<Self, JitError> {
        let available = thread::available_parallelism()
            .map(|value| value.get())
            .unwrap_or(1)
            .max(1);
        let requested = if config.workers == 0 {
            available.saturating_sub(1).clamp(1, 4)
        } else {
            config.workers
        };
        let worker_count = requested.clamp(1, available);
        let capacity = if config.queue_capacity == 0 {
            worker_count.saturating_mul(4)
        } else {
            config.queue_capacity.max(worker_count)
        };
        let inner = Arc::new(PoolInner {
            queue: Queue {
                jobs: Mutex::new(VecDeque::new()),
                available: Condvar::new(),
                space: Condvar::new(),
                shutdown: AtomicBool::new(false),
            },
            capacity,
            batches: AtomicU64::new(0),
            submitted: AtomicU64::new(0),
            completed: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            cancelled: AtomicU64::new(0),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let worker_inner = Arc::clone(&inner);
            match thread::Builder::new()
                .name(format!("elvora-translate-{index}"))
                .spawn(move || worker_loop(worker_inner))
            {
                Ok(handle) => workers.push(handle),
                Err(error) => {
                    inner.queue.shutdown.store(true, Ordering::Release);
                    inner.queue.available.notify_all();
                    for worker in workers.drain(..) {
                        let _ = worker.join();
                    }
                    return Err(JitError::Worker {
                        detail: format!("cannot start translation worker: {error}"),
                    });
                }
            }
        }
        Ok(Self {
            inner,
            workers,
            worker_count,
        })
    }

    /// Actual number of workers after host clamping.
    pub fn worker_count(&self) -> usize {
        self.worker_count
    }

    pub fn stats(&self) -> TranslationPoolStats {
        TranslationPoolStats {
            workers: self.worker_count,
            batches: self.inner.batches.load(Ordering::Relaxed),
            blocks_submitted: self.inner.submitted.load(Ordering::Relaxed),
            blocks_completed: self.inner.completed.load(Ordering::Relaxed),
            blocks_failed: self.inner.failed.load(Ordering::Relaxed),
            blocks_cancelled: self.inner.cancelled.load(Ordering::Relaxed),
        }
    }

    pub fn queue_depth(&self) -> usize {
        lock_recover(&self.inner.queue.jobs).len()
    }

    /// Translate independent decoded blocks and return results in input order.
    ///
    /// The call does not insert into a JIT engine or persistent cache. The caller owns publication
    /// and must validate the returned block against its plan before mapping code.
    pub fn translate_batch(
        &self,
        blocks: Vec<Vec<Instruction>>,
        level: OptimizationLevel,
    ) -> Result<Vec<TranslatedBlock>, JitError> {
        if blocks.is_empty() {
            return Ok(Vec::new());
        }
        if self.inner.queue.shutdown.load(Ordering::Acquire) {
            return Err(JitError::Worker {
                detail: "translation pool is shut down".to_string(),
            });
        }
        self.inner.batches.fetch_add(1, Ordering::Relaxed);

        let count = blocks.len();
        // A chunk amortises queue and result-channel traffic. Chunks are contiguous so the owner
        // can put results back in input order without a shared result map.
        let chunk_size = count.div_ceil(self.worker_count.saturating_mul(4)).max(1);
        let (result_tx, result_rx) = mpsc::channel();
        let mut iterator = blocks.into_iter();
        let mut start = 0_usize;
        while start < count {
            let take = chunk_size.min(count - start);
            let chunk_blocks: Vec<Vec<Instruction>> = iterator.by_ref().take(take).collect();
            self.submit(Job {
                start,
                blocks: chunk_blocks,
                level,
                result: result_tx.clone(),
            })?;
            start += take;
        }
        drop(result_tx);

        let chunk_count = count.div_ceil(chunk_size);
        let mut results: Vec<Option<Result<Vec<TranslatedBlock>, JitError>>> =
            (0..chunk_count).map(|_| None).collect();
        for _ in 0..chunk_count {
            let (start, result) = match result_rx.recv_timeout(RESULT_TIMEOUT) {
                Ok(result) => result,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.cancel_pending();
                    return Err(JitError::Worker {
                        detail: "translation worker did not return a result".to_string(),
                    });
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.cancel_pending();
                    return Err(JitError::Worker {
                        detail: "translation workers stopped before returning every result"
                            .to_string(),
                    });
                }
            };
            let index = start / chunk_size;
            if start >= count || start % chunk_size != 0 || index >= chunk_count {
                return Err(JitError::Worker {
                    detail: "translation worker returned an invalid chunk index".to_string(),
                });
            }
            results[index] = Some(result);
        }

        let mut ordered = Vec::with_capacity(count);
        for result in results {
            match result {
                Some(Ok(translated)) => ordered.extend(translated),
                Some(Err(error)) => return Err(error),
                None => {
                    return Err(JitError::Worker {
                        detail: "translation worker lost a result".to_string(),
                    });
                }
            }
        }
        if ordered.len() != count {
            return Err(JitError::Worker {
                detail: "translation worker returned the wrong block count".to_string(),
            });
        }
        Ok(ordered)
    }

    fn cancel_pending(&self) -> u64 {
        let mut queue = lock_recover(&self.inner.queue.jobs);
        let cancelled = queue.iter().map(|job| job.blocks.len() as u64).sum();
        queue.clear();
        self.inner.cancelled.fetch_add(cancelled, Ordering::Relaxed);
        cancelled
    }

    fn submit(&self, job: Job) -> Result<(), JitError> {
        let mut queue = lock_recover(&self.inner.queue.jobs);
        while queue.len() >= self.inner.capacity
            && !self.inner.queue.shutdown.load(Ordering::Acquire)
        {
            queue = self
                .inner
                .queue
                .space
                .wait(queue)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
        if self.inner.queue.shutdown.load(Ordering::Acquire) {
            return Err(JitError::Worker {
                detail: "translation pool is shut down".to_string(),
            });
        }
        let blocks = job.blocks.len() as u64;
        queue.push_back(job);
        self.inner.submitted.fetch_add(blocks, Ordering::Relaxed);
        self.inner.queue.available.notify_one();
        Ok(())
    }
}

impl Drop for TranslationPool {
    fn drop(&mut self) {
        let cancelled = {
            let mut queue = lock_recover(&self.inner.queue.jobs);
            let cancelled = queue.iter().map(|job| job.blocks.len() as u64).sum();
            queue.clear();
            self.inner.queue.shutdown.store(true, Ordering::Release);
            cancelled
        };
        self.inner.cancelled.fetch_add(cancelled, Ordering::Relaxed);
        self.inner.queue.available.notify_all();
        self.inner.queue.space.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(inner: Arc<PoolInner>) {
    loop {
        let job = {
            let mut queue = lock_recover(&inner.queue.jobs);
            while queue.is_empty() && !inner.queue.shutdown.load(Ordering::Acquire) {
                queue = inner
                    .queue
                    .available
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            if inner.queue.shutdown.load(Ordering::Acquire) {
                return;
            }
            let Some(job) = queue.pop_front() else {
                continue;
            };
            inner.queue.space.notify_one();
            job
        };

        let block_count = job.blocks.len() as u64;
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            let mut translated = Vec::with_capacity(job.blocks.len());
            for instructions in &job.blocks {
                let result =
                    translate_with_options(instructions, OptimizationOptions { level: job.level })
                        .map_err(|source| JitError::Translation {
                            address: source.address,
                            source,
                        })?;
                translated.push(result);
            }
            Ok::<Vec<TranslatedBlock>, JitError>(translated)
        }))
        .unwrap_or_else(|_| {
            Err(JitError::Worker {
                detail: "translation worker panicked".to_string(),
            })
        });

        inner.completed.fetch_add(block_count, Ordering::Relaxed);
        if outcome.is_err() {
            inner.failed.fetch_add(block_count, Ordering::Relaxed);
        }
        let _ = job.result.send((job.start, outcome));
        inner.queue.space.notify_one();
    }
}

fn lock_recover<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
