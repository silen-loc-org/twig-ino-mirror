//! Background jobs for the Deploy tab. A job runs on its own thread and keeps
//! every event it produces. The page polls for the events it has not seen yet,
//! so progress shows while the work runs. Only one job runs at a time.

use std::{
    panic::{self, AssertUnwindSafe},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    thread,
};

use serde_json::{Value, json};

/// One unit of work and the events it has produced so far.
pub struct Job {
    id: String,
    kind: &'static str,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    events: Vec<Value>,
    outcome: Outcome,
}

#[derive(Default)]
enum Outcome {
    #[default]
    Running,
    Succeeded(Value),
    Failed(String),
}

impl Job {
    pub fn new(kind: &'static str) -> Self {
        Self {
            id: format!("{:016x}", rand::random::<u64>()),
            kind,
            state: Mutex::new(State::default()),
        }
    }

    pub fn step(&self, message: &str) {
        self.push(json!({ "type": "step", "message": message }));
    }

    pub fn output(&self, stream: &str, line: &str) {
        self.push(json!({ "type": "output", "stream": stream, "line": line }));
    }

    /// Records an event produced by a child process or by this job.
    pub fn push(&self, event: Value) {
        self.lock().events.push(event);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_running(&self) -> bool {
        matches!(self.lock().outcome, Outcome::Running)
    }

    fn finish(&self, outcome: Outcome) {
        self.lock().outcome = outcome;
    }

    /// The job's status and the events from index `after` on.
    pub fn snapshot(&self, after: usize) -> Value {
        let state = self.lock();
        let (status, result, error) = match &state.outcome {
            Outcome::Running => ("running", Value::Null, Value::Null),
            Outcome::Succeeded(result) => ("succeeded", result.clone(), Value::Null),
            Outcome::Failed(message) => ("failed", Value::Null, json!(message)),
        };
        json!({
            "id": self.id,
            "kind": self.kind,
            "status": status,
            "events": state.events.get(after..).unwrap_or_default(),
            "next": state.events.len(),
            "result": result,
            "error": error,
        })
    }
}

/// The job the console is running or last ran.
#[derive(Default)]
pub struct Jobs {
    current: Option<Arc<Job>>,
}

/// Returned when a job is still running.
pub struct Busy;

impl Jobs {
    pub fn find(&self, id: &str) -> Option<Arc<Job>> {
        self.current.as_ref().filter(|job| job.id == id).cloned()
    }

    /// Starts `work` on a new thread and returns the job's id. The work's
    /// result, or its error message, becomes the job's outcome.
    pub fn start<F>(&mut self, kind: &'static str, work: F) -> Result<String, Busy>
    where
        F: FnOnce(&Job) -> Result<Value, String> + Send + 'static,
    {
        if self.current.as_ref().is_some_and(|job| job.is_running()) {
            return Err(Busy);
        }
        let job = Arc::new(Job::new(kind));
        let id = job.id.clone();
        self.current = Some(Arc::clone(&job));
        thread::spawn(move || {
            let run = panic::catch_unwind(AssertUnwindSafe(|| work(&job)));
            let outcome = match run {
                Ok(Ok(result)) => Outcome::Succeeded(result),
                Ok(Err(message)) => Outcome::Failed(message),
                Err(_) => Outcome::Failed("the job stopped unexpectedly".to_owned()),
            };
            job.finish(outcome);
        });
        Ok(id)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use serde_json::json;

    use super::{Busy, Jobs};

    fn wait_for_outcome(jobs: &Jobs, id: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = jobs.find(id).unwrap().snapshot(0);
            if snapshot["status"] != "running" || Instant::now() > deadline {
                return snapshot;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn keeps_events_and_the_result_of_a_job() {
        let mut jobs = Jobs::default();
        let id = jobs
            .start("check", |job| {
                job.step("Cloning");
                job.output("stderr", "Receiving objects");
                Ok(json!({ "version": "1.0.0" }))
            })
            .ok()
            .unwrap();
        let snapshot = wait_for_outcome(&jobs, &id);
        assert_eq!(snapshot["status"], "succeeded");
        assert_eq!(snapshot["result"]["version"], "1.0.0");
        assert_eq!(snapshot["events"].as_array().unwrap().len(), 2);
        assert_eq!(snapshot["events"][0]["type"], "step");
        assert_eq!(snapshot["next"], 2);
        assert_eq!(jobs.find(&id).unwrap().snapshot(2)["events"], json!([]));
    }

    #[test]
    fn reports_a_failure_and_a_panic_as_failed_jobs() {
        let mut jobs = Jobs::default();
        let id = jobs
            .start("release", |_| Err("ino exited with status 1".to_owned()))
            .ok()
            .unwrap();
        let snapshot = wait_for_outcome(&jobs, &id);
        assert_eq!(snapshot["status"], "failed");
        assert_eq!(snapshot["error"], "ino exited with status 1");

        let id = jobs.start("release", |_| panic!("boom")).ok().unwrap();
        assert_eq!(wait_for_outcome(&jobs, &id)["status"], "failed");
    }

    #[test]
    fn refuses_a_second_job_while_one_runs() {
        let mut jobs = Jobs::default();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let _first = jobs
            .start("release", move |_| {
                let _ = held.recv();
                Ok(json!({}))
            })
            .ok()
            .unwrap();
        assert!(matches!(jobs.start("check", |_| Ok(json!({}))), Err(Busy)));
        let _ = release.send(());
    }
}
