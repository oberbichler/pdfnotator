//! MCP Tasks extension (`io.modelcontextprotocol/tasks`, revision 2026-07-28).
//!
//! A client that declares the extension in a request's `_meta` gets a task
//! handle for `wait_for_feedback` instead of a blocking call: it polls
//! `tasks/get` until the user has commented. Nothing has to stay open, so
//! client timeouts (often ~60 s) no longer cut the wait short.
//!
//! Spec: <https://github.com/modelcontextprotocol/ext-tasks>

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::sync::Notify;

/// Extension identifier, in `extensions` of client and server capabilities.
pub const EXTENSION: &str = "io.modelcontextprotocol/tasks";
/// Per-request client capabilities (`params._meta`).
pub const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
/// Suggested `tasks/get` interval: comments should reach the agent promptly.
pub const POLL_INTERVAL_MS: u64 = 1000;
/// How long a task can be fetched after its wait ended at the latest.
const KEEP_FINISHED: Duration = Duration::from_mins(10);
/// A working task nobody polled for this long was abandoned (crashed client):
/// its wait stops, so it cannot take the user's next comments.
pub const ABANDONED: Duration = Duration::from_secs(30);
/// Comments in a result nobody fetched within this time go back to the queue.
pub const UNFETCHED: Duration = Duration::from_mins(1);

/// Puts the comments of an undelivered result back (see `Document::requeue`).
pub type Requeue = Box<dyn FnOnce() + Send>;

/// Outcome of [`Tasks::cancel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cancel {
    Cancelled,
    /// Completed (or cancelled) before; acknowledged, but nothing changes.
    Finished,
    Unknown,
}

/// Did the client declare the Tasks extension on this request?
pub fn declared(params: &Value) -> bool {
    params
        .get("_meta")
        .and_then(|m| m.get(META_CAPABILITIES))
        .and_then(|c| c.get("extensions"))
        .and_then(|e| e.get(EXTENSION))
        .is_some_and(Value::is_object)
}

/// `-32021` for `tasks/*` requests from clients that did not declare the extension.
pub fn missing_capability(id: Value) -> Value {
    super::error_response(
        id,
        super::code::MISSING_REQUIRED_CLIENT_CAPABILITY,
        "Missing required client capability",
        json!({ "requiredCapabilities": { "extensions": { EXTENSION: {} } } }),
    )
}

/// The `taskId` param of a `tasks/*` request.
pub fn task_id(params: &Value) -> Option<&str> {
    params.get("taskId").and_then(Value::as_str)
}

#[derive(Debug, Clone)]
enum State {
    Working,
    Completed(Value),
    Cancelled,
}

struct Entry {
    created: SystemTime,
    updated: SystemTime,
    ttl: Duration,
    state: State,
    cancel: Arc<Notify>,
    /// Notified when an undelivered result is fetched, cancelled or expired, so the
    /// unfetched-requeue sleeper ends right away instead of idling for `UNFETCHED`.
    settled: Arc<Notify>,
    /// Last `tasks/get` (or creation).
    polled: Instant,
    /// Set while a completed result with comments was not fetched yet.
    undelivered: Option<Requeue>,
}

impl std::fmt::Debug for Entry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Entry")
            .field("state", &self.state)
            .field("undelivered", &self.undelivered.is_some())
            .finish_non_exhaustive()
    }
}

impl Entry {
    fn expired(&self, now: SystemTime) -> bool {
        now.duration_since(self.created).unwrap_or_default() > self.ttl
    }

    /// The task as `tasks/get` and `CreateTaskResult` describe it.
    fn describe(&self, id: &str, result_type: &str) -> Value {
        let mut v = json!({
            "resultType": result_type,
            "taskId": id,
            "createdAt": rfc3339(self.created),
            "lastUpdatedAt": rfc3339(self.updated),
            "ttlMs": u64::try_from(self.ttl.as_millis()).unwrap_or(u64::MAX),
        });
        match &self.state {
            State::Working => {
                v["status"] = "working".into();
                v["statusMessage"] = "Waiting for user feedback".into();
                v["pollIntervalMs"] = POLL_INTERVAL_MS.into();
            }
            State::Completed(result) => {
                v["status"] = "completed".into();
                v["result"] = result.clone();
            }
            State::Cancelled => {
                v["status"] = "cancelled".into();
            }
        }
        v
    }
}

/// Running and recently finished tasks of this viewer.
#[derive(Debug, Default)]
pub struct Tasks {
    map: Mutex<HashMap<String, Entry>>,
}

impl Tasks {
    /// Register a task whose work takes at most `work`. Returns its id, the
    /// cancel signal for the work and the `CreateTaskResult`.
    pub fn create(&self, work: Duration) -> (String, Arc<Notify>, Value) {
        let id = uuid::Uuid::new_v4().simple().to_string(); // 122 random bits: unguessable
        let now = SystemTime::now();
        let entry = Entry {
            created: now,
            updated: now,
            ttl: work + KEEP_FINISHED,
            state: State::Working,
            cancel: Arc::new(Notify::new()),
            settled: Arc::new(Notify::new()),
            polled: Instant::now(),
            undelivered: None,
        };
        let created = entry.describe(&id, "task");
        let cancel = entry.cancel.clone();
        let expired = {
            let mut map = self.map.lock().unwrap();
            let expired = Self::sweep(&mut map, now);
            map.insert(id.clone(), entry);
            expired
        };
        run(expired);
        (id, cancel, created)
    }

    /// Remove expired tasks; returns the requeues of their unfetched comments.
    fn sweep(map: &mut HashMap<String, Entry>, now: SystemTime) -> Vec<Requeue> {
        let mut requeues = Vec::new();
        map.retain(|_, e| {
            if e.expired(now) {
                if let Some(req) = e.undelivered.take() {
                    e.settled.notify_one();
                    requeues.push(req);
                }
                false
            } else {
                true
            }
        });
        requeues
    }

    /// Store the result of a finished task. `requeue` puts its comments back
    /// should the result never be fetched (or the task was cancelled meanwhile).
    /// Returns a signal notified once the undelivered result is fetched or dropped
    /// (`None` if there were no comments to guard).
    pub fn complete(&self, id: &str, result: Value, requeue: Option<Requeue>) -> Option<Arc<Notify>> {
        let (unused, settled) = {
            let mut map = self.map.lock().unwrap();
            match map.get_mut(id) {
                Some(e) if matches!(e.state, State::Working) => {
                    e.state = State::Completed(result);
                    e.updated = SystemTime::now();
                    if requeue.is_some() {
                        // its comments go back after `UNFETCHED` (`release_unfetched`):
                        // announce that end instead of the longer default
                        let age = e.updated.duration_since(e.created).unwrap_or_default();
                        e.ttl = e.ttl.min(age + UNFETCHED);
                    }
                    let settled = requeue.is_some().then(|| e.settled.clone());
                    e.undelivered = requeue;
                    (None, settled)
                }
                _ => (requeue, None),
            }
        };
        run(unused);
        settled
    }

    /// `tasks/get` result, `None` for unknown or expired tasks. Fetching a
    /// completed result delivers its comments.
    pub fn get(&self, id: &str) -> Option<Value> {
        let now = SystemTime::now();
        let (result, expired) = {
            let mut map = self.map.lock().unwrap();
            if map.get(id).is_some_and(|e| e.expired(now)) {
                let expired = map.remove(id).and_then(|mut e| {
                    let req = e.undelivered.take();
                    if req.is_some() {
                        e.settled.notify_one();
                    }
                    req
                });
                (None, expired)
            } else {
                let result = map.get_mut(id).map(|e| {
                    e.polled = Instant::now();
                    if matches!(e.state, State::Completed(_)) && e.undelivered.take().is_some() {
                        e.settled.notify_one();
                    }
                    e.describe(id, "complete")
                });
                (result, None)
            }
        };
        run(expired);
        result
    }

    /// Cancel a working task. A finished one stays as it is, but comments in a
    /// result that was never fetched go back to the queue.
    pub fn cancel(&self, id: &str) -> Cancel {
        let (outcome, requeue) = {
            let mut map = self.map.lock().unwrap();
            let Some(e) = map.get_mut(id) else {
                return Cancel::Unknown;
            };
            if matches!(e.state, State::Working) {
                e.state = State::Cancelled;
                e.updated = SystemTime::now();
                // notify_one keeps a permit, so a cancel that races ahead of the wait is not lost
                e.cancel.notify_one();
                (Cancel::Cancelled, None)
            } else {
                let req = e.undelivered.take();
                if req.is_some() {
                    e.settled.notify_one();
                }
                (Cancel::Finished, req)
            }
        };
        run(requeue);
        outcome
    }

    /// Time since a working task was last polled (`None` if not working).
    pub fn idle(&self, id: &str) -> Option<Duration> {
        let map = self.map.lock().unwrap();
        let e = map.get(id)?;
        matches!(e.state, State::Working).then(|| e.polled.elapsed())
    }

    /// Put the comments of a completed but unfetched result back in the queue
    /// and expire the task so a late `tasks/get` cannot deliver them a second time.
    pub fn release_unfetched(&self, id: &str) {
        let requeue = {
            let mut map = self.map.lock().unwrap();
            let req = map.get_mut(id).and_then(|e| e.undelivered.take());
            if req.is_some() {
                map.remove(id);
            }
            req
        };
        run(requeue);
    }

    /// Whether a non-expired task with this id exists (for `tasks/update`).
    pub fn contains(&self, id: &str) -> bool {
        let now = SystemTime::now();
        self.map.lock().unwrap().get(id).is_some_and(|e| !e.expired(now))
    }
}

/// Run requeues outside the task map's lock (they lock the document).
fn run(requeues: impl IntoIterator<Item = Requeue>) {
    for requeue in requeues {
        requeue();
    }
}

/// ISO 8601 / RFC 3339 UTC timestamp, e.g. `2026-11-22T10:30:00Z`.
pub fn rfc3339(t: SystemTime) -> String {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // civil-from-days (Howard Hinnant), valid for all dates after 1970
    let z = days + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + u64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let t = UNIX_EPOCH + Duration::from_mins(29_922_270); // 2026-11-22 08:30 UTC
        assert_eq!(rfc3339(t), "2026-11-22T08:30:00Z");
        let leap = UNIX_EPOCH + Duration::from_hours(264_384); // 2000-02-29
        assert_eq!(rfc3339(leap), "2000-02-29T00:00:00Z");
    }

    #[test]
    fn detects_the_declared_extension() {
        let with = json!({ "_meta": { META_CAPABILITIES: { "extensions": { EXTENSION: {} } } } });
        assert!(declared(&with));
        assert!(!declared(&json!({ "_meta": { META_CAPABILITIES: {} } })));
        assert!(!declared(&json!({})));
    }

    #[test]
    fn task_lifecycle() {
        let tasks = Tasks::default();
        let (id, _cancel, created) = tasks.create(Duration::from_mins(1));
        assert_eq!(created["resultType"], "task");
        assert_eq!(created["status"], "working");
        assert_eq!(created["ttlMs"], 660_000);
        assert_eq!(tasks.get(&id).unwrap()["resultType"], "complete");
        assert_eq!(tasks.get(&id).unwrap()["status"], "working");

        tasks.complete(&id, json!({ "content": [] }), None);
        let done = tasks.get(&id).unwrap();
        assert_eq!(done["status"], "completed");
        assert_eq!(done["result"]["content"], json!([]));
        assert!(tasks.get("nope").is_none());
    }

    #[tokio::test]
    async fn cancelling_signals_the_work_and_wins_over_a_late_result() {
        let tasks = Tasks::default();
        let (id, cancel, _) = tasks.create(Duration::from_mins(1));
        assert_eq!(tasks.cancel(&id), Cancel::Cancelled);
        cancel.notified().await; // permit stored
        let requeued = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = requeued.clone();
        tasks.complete(
            &id,
            json!({ "content": [] }),
            Some(Box::new(move || {
                flag.store(true, std::sync::atomic::Ordering::SeqCst);
            })),
        );
        assert_eq!(tasks.get(&id).unwrap()["status"], "cancelled");
        assert!(
            requeued.load(std::sync::atomic::Ordering::SeqCst),
            "a late result's comments go back"
        );
        assert_eq!(tasks.cancel("nope"), Cancel::Unknown);
    }

    fn flagged() -> (Arc<std::sync::atomic::AtomicBool>, Requeue) {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let f = flag.clone();
        (
            flag,
            Box::new(move || f.store(true, std::sync::atomic::Ordering::SeqCst)),
        )
    }

    #[test]
    fn fetched_results_are_delivered_unfetched_ones_go_back() {
        let tasks = Tasks::default();
        let (id, _, _) = tasks.create(Duration::from_mins(1));
        let (flag, requeue) = flagged();
        tasks.complete(&id, json!({}), Some(requeue));
        tasks.get(&id);
        tasks.release_unfetched(&id);
        assert!(
            !flag.load(std::sync::atomic::Ordering::SeqCst),
            "fetched: delivered"
        );

        let (id, _, _) = tasks.create(Duration::from_mins(1));
        let (flag, requeue) = flagged();
        tasks.complete(&id, json!({}), Some(requeue));
        tasks.release_unfetched(&id);
        assert!(
            flag.load(std::sync::atomic::Ordering::SeqCst),
            "never fetched: back to the queue"
        );
        assert!(
            tasks.get(&id).is_none(),
            "expired after requeue so comments cannot be delivered twice"
        );
    }

    #[test]
    fn cancelling_a_finished_task_changes_nothing_but_saves_its_comments() {
        let tasks = Tasks::default();
        let (id, _, _) = tasks.create(Duration::from_mins(1));
        let (flag, requeue) = flagged();
        tasks.complete(&id, json!({}), Some(requeue));
        assert_eq!(tasks.cancel(&id), Cancel::Finished);
        assert!(flag.load(std::sync::atomic::Ordering::SeqCst));
        assert_eq!(tasks.get(&id).unwrap()["status"], "completed");
    }

    #[test]
    fn tracks_how_long_a_working_task_was_not_polled() {
        let tasks = Tasks::default();
        let (id, _, _) = tasks.create(Duration::from_mins(1));
        assert!(tasks.idle(&id).unwrap() < Duration::from_secs(1));
        tasks.complete(&id, json!({}), None);
        assert_eq!(tasks.idle(&id), None);
    }

    #[tokio::test]
    async fn fetching_completed_task_signals_settled_immediately() {
        let tasks = Tasks::default();
        let (id, _, _) = tasks.create(Duration::from_mins(1));
        let (_, requeue) = flagged();
        let settled = tasks
            .complete(&id, json!({ "content": [] }), Some(requeue))
            .unwrap();
        assert!(tasks.get(&id).is_some());
        tokio::time::timeout(Duration::from_millis(50), settled.notified())
            .await
            .expect("settled must be notified on fetch");

        let (id2, _, _) = tasks.create(Duration::from_mins(1));
        assert!(tasks.complete(&id2, json!({ "content": [] }), None).is_none());
    }
}
