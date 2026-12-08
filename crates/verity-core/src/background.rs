#[cfg(not(verus_only))]
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, VecDeque};

pub const DEFAULT_WAKE_QUEUE_CAPACITY: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[cfg_attr(not(verus_only), derive(Serialize, Deserialize))]
pub struct BackgroundThreshold {
    pub secs: u64,
}

impl BackgroundThreshold {
    pub const fn new(secs: u64) -> Self {
        Self { secs }
    }

    pub const fn disabled() -> Self {
        Self { secs: 0 }
    }

    pub const fn should_auto_background(self, elapsed_secs: u64) -> bool {
        self.secs > 0 && elapsed_secs >= self.secs
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(verus_only), derive(Serialize, Deserialize))]
pub enum TaskRunState {
    Foreground,
    Backgrounded,
    CompletedPendingWake,
    Notified,
}

pub const fn transition_to_background(state: TaskRunState) -> Result<TaskRunState, &'static str> {
    match state {
        TaskRunState::Foreground => Ok(TaskRunState::Backgrounded),
        TaskRunState::Backgrounded => Err("task is already backgrounded"),
        TaskRunState::CompletedPendingWake | TaskRunState::Notified => {
            Err("cannot background a completed task")
        }
    }
}

pub const fn parent_abort_cancels(state: TaskRunState) -> bool {
    matches!(state, TaskRunState::Foreground)
}

pub const fn record_completion(state: TaskRunState) -> TaskRunState {
    match state {
        TaskRunState::Foreground => TaskRunState::Notified,
        TaskRunState::Backgrounded => TaskRunState::CompletedPendingWake,
        TaskRunState::CompletedPendingWake => TaskRunState::CompletedPendingWake,
        TaskRunState::Notified => TaskRunState::Notified,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedWakeQueue<T: Copy + Eq + Default, const CAP: usize> {
    pending: [T; CAP],
    pending_len: usize,
    notified: [T; CAP],
    notified_len: usize,
}

impl<T: Copy + Eq + Default, const CAP: usize> Default for BoundedWakeQueue<T, CAP> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Copy + Eq + Default, const CAP: usize> BoundedWakeQueue<T, CAP> {
    pub fn new() -> Self {
        Self {
            pending: [T::default(); CAP],
            pending_len: 0,
            notified: [T::default(); CAP],
            notified_len: 0,
        }
    }

    pub fn pending_len(&self) -> usize {
        self.pending_len
    }

    pub fn is_empty(&self) -> bool {
        self.pending_len == 0
    }

    pub fn has_notified(&self, task_id: T) -> bool {
        let mut i = 0;
        while i < self.notified_len {
            if self.notified[i] == task_id {
                return true;
            }
            i += 1;
        }
        false
    }

    pub fn enqueue_once(&mut self, task_id: T) -> bool {
        if self.has_notified(task_id) || self.pending_len >= CAP || self.notified_len >= CAP {
            return false;
        }
        self.notified[self.notified_len] = task_id;
        self.notified_len += 1;
        self.pending[self.pending_len] = task_id;
        self.pending_len += 1;
        true
    }

    pub fn drain_batch(&mut self, max_batch: usize, out: &mut [T]) -> usize {
        let limit = if max_batch < out.len() {
            max_batch
        } else {
            out.len()
        };
        let count = if limit < self.pending_len {
            limit
        } else {
            self.pending_len
        };
        let mut i = 0;
        while i < count {
            out[i] = self.pending[i];
            i += 1;
        }
        let remaining = self.pending_len - count;
        let mut j = 0;
        while j < remaining {
            self.pending[j] = self.pending[count + j];
            j += 1;
        }
        self.pending_len = remaining;
        count
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeQueue {
    capacity: usize,
    pending: VecDeque<String>,
    notified: BTreeSet<String>,
}

impl Default for WakeQueue {
    fn default() -> Self {
        Self::new(DEFAULT_WAKE_QUEUE_CAPACITY)
    }
}

impl WakeQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            pending: VecDeque::with_capacity(capacity.min(DEFAULT_WAKE_QUEUE_CAPACITY)),
            notified: BTreeSet::new(),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    pub fn pending_len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn has_notified(&self, task_id: &str) -> bool {
        self.notified.contains(task_id)
    }

    pub fn enqueue_once(&mut self, task_id: impl Into<String>) -> bool {
        let task_id = task_id.into();
        if self.notified.contains(&task_id) || self.pending.len() >= self.capacity {
            return false;
        }
        self.notified.insert(task_id.clone());
        self.pending.push_back(task_id);
        true
    }

    pub fn drain_batch(&mut self, max_batch: usize) -> Vec<String> {
        let count = max_batch.min(self.pending.len());
        let mut batch = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(id) = self.pending.pop_front() {
                batch.push(id);
            }
        }
        batch
    }
}
