use burl_core::{
    normalize_queue_name, BurlError, JobQueueLimitsConfig, JobQueueStatus, QueueUsageSummary,
    Result, UserQueueUsage, DEFAULT_QUEUE_NAME,
};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use uuid::Uuid;

/// Identifies the logical owner of a queued/running job for fair-use accounting and limit lookups.
#[derive(Debug, Clone)]
pub struct JobOwner {
    pub user_id: Option<Uuid>,
    pub username: Option<String>,
    pub display_name: Option<String>,
}

impl JobOwner {
    pub fn from_actor(user_id: Option<Uuid>, username: &str, display_name: &str) -> Self {
        let uname = username.trim();
        let dname = display_name.trim();
        Self {
            user_id,
            username: (!uname.is_empty()).then(|| uname.to_string()),
            display_name: if !dname.is_empty() {
                Some(dname.to_string())
            } else if !uname.is_empty() {
                Some(uname.to_string())
            } else {
                None
            },
        }
    }

    pub fn key(&self) -> String {
        if let Some(uid) = self.user_id {
            uid.to_string()
        } else if let Some(ref uname) = self.username {
            format!("user:{uname}")
        } else {
            "__anonymous__".to_string()
        }
    }
}

pub fn resolve_queue_key(raw: Option<&str>) -> String {
    raw.and_then(normalize_queue_name)
        .unwrap_or_else(|| DEFAULT_QUEUE_NAME.to_string())
}

/// Outcome returned by [`FairJobScheduler::enqueue`].
pub enum AcquireOutcome {
    /// Execution slot acquired immediately without waiting.
    Immediate(FairJobPermit),
    /// Job was placed into the fair-use queue and will receive a permit when a slot opens.
    Queued {
        rx: oneshot::Receiver<FairJobPermit>,
        queue: String,
        queue_position: usize,
        user_active: usize,
        user_limit: Option<usize>,
        queue_active: usize,
        queue_limit: Option<usize>,
        global_active: usize,
        global_limit: Option<usize>,
        fair_scheduling: bool,
    },
}

/// RAII execution slot guard. Dropping the permit releases the user, queue, and global slot
/// and immediately dispatches the next fairest eligible queued job.
pub struct FairJobPermit {
    scheduler: Arc<FairJobScheduler>,
    queue: String,
    owner_key: String,
    armed: bool,
}

impl FairJobPermit {
    fn new(scheduler: Arc<FairJobScheduler>, queue: String, owner_key: String) -> Self {
        Self {
            scheduler,
            queue,
            owner_key,
            armed: true,
        }
    }

    /// Prevents `Drop` from re-acquiring the scheduler mutex when a permit could not be delivered.
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for FairJobPermit {
    fn drop(&mut self) {
        if self.armed {
            self.scheduler.release_slot(&self.queue, &self.owner_key);
        }
    }
}

struct QueuedJobEntry {
    job_id: Uuid,
    enqueued_seq: u64,
    tx: oneshot::Sender<FairJobPermit>,
}

struct OwnerQueueBucket {
    owner: JobOwner,
    active: usize,
    last_dispatched_seq: u64,
    queue: VecDeque<QueuedJobEntry>,
}

impl OwnerQueueBucket {
    fn new(owner: JobOwner) -> Self {
        Self {
            owner,
            active: 0,
            last_dispatched_seq: 0,
            queue: VecDeque::new(),
        }
    }

    fn update_owner(&mut self, owner: &JobOwner) {
        if self.owner.user_id.is_none() && owner.user_id.is_some() {
            self.owner.user_id = owner.user_id;
        }
        if owner.username.is_some() {
            self.owner.username = owner.username.clone();
        }
        if owner.display_name.is_some() {
            self.owner.display_name = owner.display_name.clone();
        }
    }
}

struct SchedulerState {
    server_default_global_max: usize,
    server_default_user_max_concurrent: Option<usize>,
    server_default_user_max_queued: Option<usize>,
    limits: JobQueueLimitsConfig,
    active_total: usize,
    queued_total: usize,
    next_enqueue_seq: u64,
    next_dispatch_seq: u64,
    active_by_queue: BTreeMap<String, usize>,
    queued_by_queue: BTreeMap<String, usize>,
    /// Keyed by `(queue_name, owner_key)`.
    buckets: BTreeMap<(String, String), OwnerQueueBucket>,
    job_to_bucket: HashMap<Uuid, (String, String)>,
}

impl SchedulerState {
    fn effective_global_cap(&self) -> Option<usize> {
        self.limits
            .effective_global_max_concurrent(self.server_default_global_max)
    }

    fn effective_queue_cap(&self, queue: &str) -> Option<usize> {
        self.limits.effective_queue_max_concurrent(queue)
    }

    fn effective_user_concurrent_cap(&self, queue: &str, owner: &JobOwner) -> Option<usize> {
        self.limits.effective_user_max_concurrent_in_queue(
            queue,
            owner.user_id,
            owner.username.as_deref(),
            self.server_default_user_max_concurrent,
        )
    }

    fn effective_user_queued_cap(&self, owner: &JobOwner) -> Option<usize> {
        self.limits.effective_user_max_queued(
            owner.user_id,
            owner.username.as_deref(),
            self.server_default_user_max_queued,
        )
    }

    fn global_has_capacity(&self) -> bool {
        match self.effective_global_cap() {
            Some(cap) => self.active_total < cap,
            None => true,
        }
    }

    fn queue_active(&self, queue: &str) -> usize {
        self.active_by_queue.get(queue).copied().unwrap_or(0)
    }

    fn queue_queued(&self, queue: &str) -> usize {
        self.queued_by_queue.get(queue).copied().unwrap_or(0)
    }

    fn queue_has_capacity(&self, queue: &str) -> bool {
        match self.effective_queue_cap(queue) {
            Some(cap) => self.queue_active(queue) < cap,
            None => true,
        }
    }

    fn bucket_has_capacity(&self, queue: &str, bucket: &OwnerQueueBucket) -> bool {
        match self.effective_user_concurrent_cap(queue, &bucket.owner) {
            Some(cap) => bucket.active < cap,
            None => true,
        }
    }

    /// Selects the next eligible `(queue, owner_key)` bucket to dispatch from.
    ///
    /// - Fair-use mode (`fair_scheduling == true`): prefers the eligible `(queue, owner)` with the
    ///   fewest active jobs in that queue, then the least-loaded queue overall, then round-robin
    ///   (`last_dispatched_seq`) and earliest `enqueued_seq`.
    /// - Strict FIFO mode (`fair_scheduling == false`): picks the eligible bucket whose head job
    ///   has the smallest `enqueued_seq`, still honoring per-queue and per-user caps.
    fn pick_next_eligible_bucket(&self) -> Option<(String, String)> {
        if !self.global_has_capacity() || self.queued_total == 0 {
            return None;
        }

        if self.limits.fair_scheduling {
            self.buckets
                .iter()
                .filter_map(|((queue, owner_key), bucket)| {
                    let head = bucket.queue.front()?;
                    if !self.queue_has_capacity(queue) || !self.bucket_has_capacity(queue, bucket) {
                        return None;
                    }
                    let q_active = self.queue_active(queue);
                    Some((
                        (
                            bucket.active,
                            q_active,
                            bucket.last_dispatched_seq,
                            head.enqueued_seq,
                        ),
                        queue,
                        owner_key,
                    ))
                })
                .min_by_key(|(rank, _, _)| *rank)
                .map(|(_, q, o)| (q.clone(), o.clone()))
        } else {
            self.buckets
                .iter()
                .filter_map(|((queue, owner_key), bucket)| {
                    let head = bucket.queue.front()?;
                    if !self.queue_has_capacity(queue) || !self.bucket_has_capacity(queue, bucket) {
                        return None;
                    }
                    Some((head.enqueued_seq, queue, owner_key))
                })
                .min_by_key(|(seq, _, _)| *seq)
                .map(|(_, q, o)| (q.clone(), o.clone()))
        }
    }

    fn prune_if_idle(&mut self, queue: &str, owner_key: &str) {
        let bkey = (queue.to_string(), owner_key.to_string());
        let remove = self
            .buckets
            .get(&bkey)
            .is_some_and(|b| b.active == 0 && b.queue.is_empty());
        if remove {
            self.buckets.remove(&bkey);
        }
        if self.active_by_queue.get(queue).copied().unwrap_or(0) == 0 {
            self.active_by_queue.remove(queue);
        }
        if self.queued_by_queue.get(queue).copied().unwrap_or(0) == 0 {
            self.queued_by_queue.remove(queue);
        }
    }
}

/// Queue-aware fair-use job scheduler enforcing global concurrency caps, per-queue concurrency caps,
/// per-user concurrency caps (applied per queue), optional per-user queue depth caps, and
/// least-active + round-robin fair-share dispatch.
pub struct FairJobScheduler {
    inner: Mutex<SchedulerState>,
}

impl FairJobScheduler {
    pub fn new(
        server_default_global_max: usize,
        server_default_user_max_concurrent: Option<usize>,
        server_default_user_max_queued: Option<usize>,
    ) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(SchedulerState {
                server_default_global_max,
                server_default_user_max_concurrent: server_default_user_max_concurrent
                    .filter(|&v| v > 0),
                server_default_user_max_queued: server_default_user_max_queued.filter(|&v| v > 0),
                limits: JobQueueLimitsConfig::default(),
                active_total: 0,
                queued_total: 0,
                next_enqueue_seq: 0,
                next_dispatch_seq: 0,
                active_by_queue: BTreeMap::new(),
                queued_by_queue: BTreeMap::new(),
                buckets: BTreeMap::new(),
                job_to_bucket: HashMap::new(),
            }),
        })
    }

    /// Updates live limits (e.g. after `PUT /api/v1/settings/job-limits` or startup load)
    /// and immediately dispatches any newly-eligible queued jobs.
    pub fn apply_limits(self: &Arc<Self>, limits: JobQueueLimitsConfig) {
        let mut st = self.inner.lock().expect("scheduler mutex poisoned");
        st.limits = limits;
        self.dispatch_available_locked(&mut st);
    }

    pub fn effective_global_max_concurrent(&self) -> usize {
        let st = self.inner.lock().expect("scheduler mutex poisoned");
        st.effective_global_cap().unwrap_or(0)
    }

    pub fn effective_default_user_max_concurrent(&self) -> Option<usize> {
        let st = self.inner.lock().expect("scheduler mutex poisoned");
        st.limits
            .effective_default_user_max_concurrent(st.server_default_user_max_concurrent)
    }

    pub fn effective_default_user_max_queued(&self) -> Option<usize> {
        let st = self.inner.lock().expect("scheduler mutex poisoned");
        st.limits
            .effective_default_user_max_queued(st.server_default_user_max_queued)
    }

    pub fn fair_scheduling(&self) -> bool {
        let st = self.inner.lock().expect("scheduler mutex poisoned");
        st.limits.fair_scheduling
    }

    /// Pre-flight check invoked at job submission (`create_job` / `resume_job`) to reject new
    /// submissions when an explicit per-user queue depth cap (`max_queued_jobs_per_user`) is full.
    pub fn check_queue_capacity(&self, queue: Option<&str>, owner: &JobOwner) -> Result<()> {
        let st = self.inner.lock().expect("scheduler mutex poisoned");
        let Some(max_queued) = st.effective_user_queued_cap(owner) else {
            return Ok(());
        };
        let queue_key = resolve_queue_key(queue);
        let owner_key = owner.key();
        let bkey = (queue_key.clone(), owner_key);
        let current_queued = st.buckets.get(&bkey).map(|b| b.queue.len()).unwrap_or(0);
        let user_active = st.buckets.get(&bkey).map(|b| b.active).unwrap_or(0);
        let user_cap = st.effective_user_concurrent_cap(&queue_key, owner);
        let user_has_slot = user_cap.is_none_or(|c| user_active < c);
        if st.global_has_capacity()
            && st.queue_has_capacity(&queue_key)
            && user_has_slot
            && current_queued == 0
        {
            return Ok(());
        }
        if current_queued >= max_queued {
            return Err(BurlError::RateLimited(format!(
                "Per-user queued job limit reached in queue '{queue_key}' ({current_queued}/{max_queued} queued). Wait for running jobs to complete or cancel queued jobs."
            )));
        }
        Ok(())
    }

    /// Attempts to acquire an execution slot immediately; otherwise places `job_id` into the
    /// `(queue, owner)` FIFO sub-queue inside the fair-use scheduler.
    pub fn enqueue(
        self: &Arc<Self>,
        job_id: Uuid,
        queue: Option<&str>,
        owner: JobOwner,
    ) -> AcquireOutcome {
        let mut st = self.inner.lock().expect("scheduler mutex poisoned");
        let queue_key = resolve_queue_key(queue);
        let owner_key = owner.key();
        let bkey = (queue_key.clone(), owner_key.clone());

        let can_start_now = {
            let bucket_has_queued = st
                .buckets
                .get(&bkey)
                .is_some_and(|b| !b.queue.is_empty());
            let bucket_active = st.buckets.get(&bkey).map(|b| b.active).unwrap_or(0);
            let user_cap = st.effective_user_concurrent_cap(&queue_key, &owner);
            let user_has_room = user_cap.is_none_or(|c| bucket_active < c);
            let other_waiting_deserves_slot = st.queued_total > 0 && st.limits.fair_scheduling && {
                st.buckets.iter().any(|((q, o), b)| {
                    (q != &queue_key || o != &owner_key)
                        && !b.queue.is_empty()
                        && st.queue_has_capacity(q)
                        && st.bucket_has_capacity(q, b)
                        && b.active <= bucket_active
                })
            };
            st.global_has_capacity()
                && st.queue_has_capacity(&queue_key)
                && user_has_room
                && !bucket_has_queued
                && !other_waiting_deserves_slot
        };

        if can_start_now {
            st.next_dispatch_seq = st.next_dispatch_seq.wrapping_add(1);
            let dispatch_seq = st.next_dispatch_seq;
            let bucket = st
                .buckets
                .entry(bkey)
                .or_insert_with(|| OwnerQueueBucket::new(owner.clone()));
            bucket.update_owner(&owner);
            bucket.active += 1;
            bucket.last_dispatched_seq = dispatch_seq;
            *st.active_by_queue.entry(queue_key.clone()).or_insert(0) += 1;
            st.active_total += 1;
            return AcquireOutcome::Immediate(FairJobPermit::new(
                Arc::clone(self),
                queue_key,
                owner_key,
            ));
        }

        let (tx, rx) = oneshot::channel();
        st.next_enqueue_seq = st.next_enqueue_seq.wrapping_add(1);
        let enqueued_seq = st.next_enqueue_seq;

        let global_limit = st.effective_global_cap();
        let queue_limit = st.effective_queue_cap(&queue_key);
        let user_limit = st.effective_user_concurrent_cap(&queue_key, &owner);
        let fair_scheduling = st.limits.fair_scheduling;

        let bucket = st
            .buckets
            .entry(bkey.clone())
            .or_insert_with(|| OwnerQueueBucket::new(owner.clone()));
        bucket.update_owner(&owner);
        bucket.queue.push_back(QueuedJobEntry {
            job_id,
            enqueued_seq,
            tx,
        });
        let user_active = bucket.active;
        *st.queued_by_queue.entry(queue_key.clone()).or_insert(0) += 1;
        st.queued_total += 1;
        let queue_position = st.queue_queued(&queue_key);
        let queue_active = st.queue_active(&queue_key);
        let global_active = st.active_total;
        st.job_to_bucket.insert(job_id, bkey);

        self.dispatch_available_locked(&mut st);

        AcquireOutcome::Queued {
            rx,
            queue: queue_key,
            queue_position,
            user_active,
            user_limit,
            queue_active,
            queue_limit,
            global_active,
            global_limit,
            fair_scheduling,
        }
    }

    /// Removes a job from the waiting queue if it has not yet been dispatched.
    pub fn cancel_queued(&self, job_id: Uuid) -> bool {
        let mut st = self.inner.lock().expect("scheduler mutex poisoned");
        let Some((queue_key, owner_key)) = st.job_to_bucket.remove(&job_id) else {
            return false;
        };
        let bkey = (queue_key.clone(), owner_key.clone());
        let mut removed = false;
        if let Some(bucket) = st.buckets.get_mut(&bkey) {
            if let Some(pos) = bucket.queue.iter().position(|e| e.job_id == job_id) {
                bucket.queue.remove(pos);
                st.queued_total = st.queued_total.saturating_sub(1);
                if let Some(q_cnt) = st.queued_by_queue.get_mut(&queue_key) {
                    *q_cnt = q_cnt.saturating_sub(1);
                }
                removed = true;
            }
        }
        st.prune_if_idle(&queue_key, &owner_key);
        removed
    }

    fn release_slot(self: &Arc<Self>, queue_key: &str, owner_key: &str) {
        let mut st = self.inner.lock().expect("scheduler mutex poisoned");
        st.active_total = st.active_total.saturating_sub(1);
        if let Some(q_cnt) = st.active_by_queue.get_mut(queue_key) {
            *q_cnt = q_cnt.saturating_sub(1);
        }
        let bkey = (queue_key.to_string(), owner_key.to_string());
        if let Some(bucket) = st.buckets.get_mut(&bkey) {
            bucket.active = bucket.active.saturating_sub(1);
        }
        st.prune_if_idle(queue_key, owner_key);
        self.dispatch_available_locked(&mut st);
    }

    fn dispatch_available_locked(self: &Arc<Self>, st: &mut SchedulerState) {
        while let Some((queue_key, owner_key)) = st.pick_next_eligible_bucket() {
            let bkey = (queue_key.clone(), owner_key.clone());
            let entry = {
                let Some(bucket) = st.buckets.get_mut(&bkey) else {
                    break;
                };
                bucket.queue.pop_front()
            };
            let Some(entry) = entry else {
                break;
            };
            st.queued_total = st.queued_total.saturating_sub(1);
            if let Some(q_cnt) = st.queued_by_queue.get_mut(&queue_key) {
                *q_cnt = q_cnt.saturating_sub(1);
            }
            st.job_to_bucket.remove(&entry.job_id);

            if entry.tx.is_closed() {
                st.prune_if_idle(&queue_key, &owner_key);
                continue;
            }

            let permit = FairJobPermit::new(
                Arc::clone(self),
                queue_key.clone(),
                owner_key.clone(),
            );
            match entry.tx.send(permit) {
                Ok(()) => {
                    st.next_dispatch_seq = st.next_dispatch_seq.wrapping_add(1);
                    let dispatch_seq = st.next_dispatch_seq;
                    st.active_total += 1;
                    *st.active_by_queue.entry(queue_key.clone()).or_insert(0) += 1;
                    if let Some(bucket) = st.buckets.get_mut(&bkey) {
                        bucket.active += 1;
                        bucket.last_dispatched_seq = dispatch_seq;
                    }
                }
                Err(mut returned_permit) => {
                    returned_permit.disarm();
                    drop(returned_permit);
                    st.prune_if_idle(&queue_key, &owner_key);
                }
            }
        }
    }

    /// Returns a live snapshot of global, per-queue, and per-user active/queued counts.
    pub fn status_snapshot(&self, filter_owner_key: Option<&str>) -> JobQueueStatus {
        let st = self.inner.lock().expect("scheduler mutex poisoned");

        let mut queue_names: BTreeMap<String, ()> = BTreeMap::new();
        for q in st.active_by_queue.keys() {
            queue_names.insert(q.clone(), ());
        }
        for q in st.queued_by_queue.keys() {
            queue_names.insert(q.clone(), ());
        }
        for q in st.limits.per_queue_max_concurrent.keys() {
            queue_names.insert(q.clone(), ());
        }
        for q in st.limits.per_queue_user_max_concurrent.keys() {
            queue_names.insert(q.clone(), ());
        }

        let mut queues: Vec<QueueUsageSummary> = queue_names
            .into_keys()
            .map(|q| QueueUsageSummary {
                active_jobs: st.queue_active(&q),
                queued_jobs: st.queue_queued(&q),
                max_concurrent_limit: st.effective_queue_cap(&q),
                per_user_max_concurrent_limit: st
                    .limits
                    .per_queue_user_max_concurrent
                    .get(&q)
                    .copied()
                    .filter(|&v| v > 0)
                    .or_else(|| {
                        st.limits.effective_default_user_max_concurrent(
                            st.server_default_user_max_concurrent,
                        )
                    }),
                queue: q,
            })
            .collect();
        queues.sort_by(|a, b| {
            b.active_jobs
                .cmp(&a.active_jobs)
                .then_with(|| b.queued_jobs.cmp(&a.queued_jobs))
                .then_with(|| a.queue.cmp(&b.queue))
        });

        let mut users: Vec<UserQueueUsage> = st
            .buckets
            .iter()
            .filter(|((_, owner_key), b)| {
                (b.active > 0 || !b.queue.is_empty())
                    && filter_owner_key.is_none_or(|fk| fk == owner_key.as_str())
            })
            .map(|((queue, owner_key), b)| UserQueueUsage {
                owner_key: owner_key.clone(),
                display_name: b.owner.display_name.clone(),
                queue: Some(queue.clone()),
                active_jobs: b.active,
                queued_jobs: b.queue.len(),
                max_concurrent_limit: st.effective_user_concurrent_cap(queue, &b.owner),
                max_queued_limit: st.effective_user_queued_cap(&b.owner),
            })
            .collect();
        users.sort_by(|a, b| {
            b.active_jobs
                .cmp(&a.active_jobs)
                .then_with(|| b.queued_jobs.cmp(&a.queued_jobs))
                .then_with(|| a.queue.cmp(&b.queue))
                .then_with(|| a.owner_key.cmp(&b.owner_key))
        });

        JobQueueStatus {
            active_total: st.active_total,
            queued_total: st.queued_total,
            effective_global_max_concurrent: st.effective_global_cap(),
            effective_default_user_max_concurrent: st
                .limits
                .effective_default_user_max_concurrent(st.server_default_user_max_concurrent),
            effective_default_user_max_queued: st
                .limits
                .effective_default_user_max_queued(st.server_default_user_max_queued),
            fair_scheduling: st.limits.fair_scheduling,
            queues,
            users,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(name: &str) -> JobOwner {
        JobOwner::from_actor(None, name, name)
    }

    #[tokio::test]
    async fn single_user_submitting_2000_jobs_only_runs_50_at_a_time() {
        let scheduler = FairJobScheduler::new(0, Some(50), None);
        let alice = owner("alice");

        let mut active_permits = Vec::new();
        let mut queued_rxs = Vec::new();

        for _ in 0..2000 {
            let id = Uuid::new_v4();
            match scheduler.enqueue(id, None, alice.clone()) {
                AcquireOutcome::Immediate(permit) => active_permits.push(permit),
                AcquireOutcome::Queued { rx, .. } => queued_rxs.push(rx),
            }
        }

        assert_eq!(active_permits.len(), 50);
        assert_eq!(queued_rxs.len(), 1950);

        let snap = scheduler.status_snapshot(None);
        assert_eq!(snap.active_total, 50);
        assert_eq!(snap.queued_total, 1950);
        assert_eq!(snap.users.len(), 1);
        assert_eq!(snap.users[0].active_jobs, 50);
        assert_eq!(snap.users[0].queued_jobs, 1950);
        assert_eq!(snap.queues.len(), 1);
        assert_eq!(snap.queues[0].queue, "default");

        active_permits.drain(0..10);
        let mut promoted = 0;
        for rx in queued_rxs.drain(0..10) {
            let permit = rx.await.expect("queued job should be promoted");
            active_permits.push(permit);
            promoted += 1;
        }
        assert_eq!(promoted, 10);
        assert_eq!(scheduler.status_snapshot(None).active_total, 50);
        assert_eq!(scheduler.status_snapshot(None).queued_total, 1940);

        drop(queued_rxs);
        drop(active_permits);
        let final_snap = scheduler.status_snapshot(None);
        assert_eq!(final_snap.active_total, 0);
        assert_eq!(final_snap.queued_total, 0);
    }

    #[tokio::test]
    async fn fair_use_queue_prevents_burst_user_from_starving_other_users() {
        let scheduler = FairJobScheduler::new(4, Some(4), None);
        let alice = owner("alice");
        let bob = owner("bob");

        let mut alice_active = Vec::new();
        let mut alice_queued = Vec::new();
        for _ in 0..10 {
            match scheduler.enqueue(Uuid::new_v4(), None, alice.clone()) {
                AcquireOutcome::Immediate(p) => alice_active.push(p),
                AcquireOutcome::Queued { rx, .. } => alice_queued.push(rx),
            }
        }
        assert_eq!(alice_active.len(), 4);
        assert_eq!(alice_queued.len(), 6);

        let mut bob_queued = Vec::new();
        for _ in 0..2 {
            match scheduler.enqueue(Uuid::new_v4(), None, bob.clone()) {
                AcquireOutcome::Immediate(_) => panic!("global capacity is full"),
                AcquireOutcome::Queued { rx, .. } => bob_queued.push(rx),
            }
        }

        alice_active.drain(0..2);

        let bob_p1 = bob_queued
            .remove(0)
            .try_recv()
            .expect("Bob's 1st job must preempt Alice's queued burst");
        let bob_p2 = bob_queued
            .remove(0)
            .try_recv()
            .expect("Bob's 2nd job must preempt Alice's queued burst");
        assert!(alice_queued[0].try_recv().is_err());

        drop(bob_p1);
        let alice_p5 = alice_queued
            .remove(0)
            .try_recv()
            .expect("Alice's queued job should run once Bob has no queued jobs");
        drop(bob_p2);
        drop(alice_p5);
        drop(alice_active);
    }

    #[tokio::test]
    async fn separate_queues_isolate_caps_and_fair_share_across_queues() {
        let scheduler = FairJobScheduler::new(0, Some(2), None);
        let mut limits = JobQueueLimitsConfig {
            default_user_max_concurrent: Some(2),
            ..Default::default()
        };
        limits.per_queue_max_concurrent.insert("gpu".into(), 1);
        scheduler.apply_limits(limits);

        let alice = owner("alice");

        // Alice fills her cap (2) in "batch" queue
        let AcquireOutcome::Immediate(_b1) =
            scheduler.enqueue(Uuid::new_v4(), Some("batch"), alice.clone())
        else {
            panic!("expected immediate batch 1");
        };
        let AcquireOutcome::Immediate(_b2) =
            scheduler.enqueue(Uuid::new_v4(), Some("batch"), alice.clone())
        else {
            panic!("expected immediate batch 2");
        };
        let AcquireOutcome::Queued { .. } =
            scheduler.enqueue(Uuid::new_v4(), Some("batch"), alice.clone())
        else {
            panic!("expected queued batch 3");
        };

        // Alice can STILL run immediately in the "gpu" queue (separate per-queue cap = 1)
        let AcquireOutcome::Immediate(g1) =
            scheduler.enqueue(Uuid::new_v4(), Some("gpu"), alice.clone())
        else {
            panic!("gpu queue should have its own capacity");
        };
        // 2nd job in "gpu" queues because per_queue_max_concurrent["gpu"] == 1
        let AcquireOutcome::Queued { rx: mut g2_rx, .. } =
            scheduler.enqueue(Uuid::new_v4(), Some("gpu"), owner("bob"))
        else {
            panic!("expected queued gpu 2");
        };

        let snap = scheduler.status_snapshot(None);
        assert_eq!(snap.active_total, 3);
        assert_eq!(snap.queued_total, 2);
        assert_eq!(snap.queues.len(), 2);

        drop(g1);
        let _g2 = g2_rx
            .try_recv()
            .expect("Bob's gpu job should run once gpu slot frees");
    }

    #[tokio::test]
    async fn round_robin_breaks_ties_when_users_have_equal_active_jobs() {
        let scheduler = FairJobScheduler::new(2, Some(2), None);
        let alice = owner("alice");
        let bob = owner("bob");

        let AcquireOutcome::Immediate(a1) =
            scheduler.enqueue(Uuid::new_v4(), None, alice.clone())
        else {
            panic!("expected immediate");
        };
        let AcquireOutcome::Immediate(b1) = scheduler.enqueue(Uuid::new_v4(), None, bob.clone())
        else {
            panic!("expected immediate");
        };

        let AcquireOutcome::Queued { rx: mut a_q1, .. } =
            scheduler.enqueue(Uuid::new_v4(), None, alice.clone())
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued { rx: mut b_q1, .. } =
            scheduler.enqueue(Uuid::new_v4(), None, bob.clone())
        else {
            panic!("expected queued");
        };

        drop(a1);
        let a2 = a_q1.try_recv().expect("Alice should refill to 1 active");
        assert!(b_q1.try_recv().is_err());

        drop(b1);
        let b2 = b_q1.try_recv().expect("Bob should refill to 1 active");

        drop(a2);
        drop(b2);
    }

    #[tokio::test]
    async fn cancel_queued_and_live_limit_update_work_cleanly() {
        let scheduler = FairJobScheduler::new(0, Some(1), None);
        let alice = owner("alice");

        let AcquireOutcome::Immediate(p1) =
            scheduler.enqueue(Uuid::new_v4(), None, alice.clone())
        else {
            panic!("expected immediate");
        };
        let cancel_id = Uuid::new_v4();
        let AcquireOutcome::Queued { rx: rx_cancel, .. } =
            scheduler.enqueue(cancel_id, None, alice.clone())
        else {
            panic!("expected queued");
        };
        let AcquireOutcome::Queued { mut rx, .. } =
            scheduler.enqueue(Uuid::new_v4(), None, alice.clone())
        else {
            panic!("expected queued");
        };

        assert!(scheduler.cancel_queued(cancel_id));
        assert!(rx_cancel.await.is_err());
        assert_eq!(scheduler.status_snapshot(None).queued_total, 1);

        scheduler.apply_limits(JobQueueLimitsConfig {
            default_user_max_concurrent: Some(2),
            ..Default::default()
        });
        let p2 = rx
            .try_recv()
            .expect("live limit increase should wake queued job immediately");
        assert_eq!(scheduler.status_snapshot(None).active_total, 2);

        drop(p1);
        drop(p2);
    }

    #[test]
    fn enforces_optional_per_user_max_queued_limit() {
        let scheduler = FairJobScheduler::new(0, Some(1), Some(2));
        let alice = owner("alice");

        assert!(scheduler.check_queue_capacity(None, &alice).is_ok());
        let AcquireOutcome::Immediate(_p1) =
            scheduler.enqueue(Uuid::new_v4(), None, alice.clone())
        else {
            panic!("expected immediate");
        };

        assert!(scheduler.check_queue_capacity(None, &alice).is_ok());
        let _q1 = scheduler.enqueue(Uuid::new_v4(), None, alice.clone());
        assert!(scheduler.check_queue_capacity(None, &alice).is_ok());
        let _q2 = scheduler.enqueue(Uuid::new_v4(), None, alice.clone());

        let err = scheduler
            .check_queue_capacity(None, &alice)
            .expect_err("3rd queued job should hit max_queued=2");
        assert!(matches!(err, BurlError::RateLimited(_)));
    }
}
