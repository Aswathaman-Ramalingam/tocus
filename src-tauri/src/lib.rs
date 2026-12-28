use serde::Serialize;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, State};

const DEFAULT_DURATION: Duration = Duration::from_secs(25 * 60);
const MIN_DURATION: Duration = Duration::from_secs(1);
const MAX_DURATION: Duration = Duration::from_secs(99 * 60 + 59);
const TIMER_UPDATE_EVENT: &str = "timer-update";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TimerStatus {
    Idle,
    Running,
    Paused,
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSnapshot {
    pub remaining_seconds: u64,
    pub status: TimerStatus,
}

struct TimerInner {
    status: TimerStatus,
    configured_duration: Duration,
    remaining: Duration,
    started_at: Option<Instant>,
    last_emitted: Option<TimerSnapshot>,
}

impl TimerInner {
    fn new() -> Self {
        Self {
            status: TimerStatus::Idle,
            configured_duration: DEFAULT_DURATION,
            remaining: DEFAULT_DURATION,
            started_at: None,
            last_emitted: None,
        }
    }

    fn remaining_at(&self, now: Instant) -> Duration {
        match (self.status, self.started_at) {
            (TimerStatus::Running, Some(started_at)) => self
                .remaining
                .saturating_sub(now.saturating_duration_since(started_at)),
            _ => self.remaining,
        }
    }

    fn sync_completion(&mut self, now: Instant) -> bool {
        if self.status == TimerStatus::Running && self.remaining_at(now).is_zero() {
            self.status = TimerStatus::Finished;
            self.remaining = Duration::ZERO;
            self.started_at = None;
            return true;
        }
        false
    }

    fn snapshot_at(&mut self, now: Instant) -> TimerSnapshot {
        self.sync_completion(now);
        TimerSnapshot {
            remaining_seconds: ceil_seconds(self.remaining_at(now)),
            status: self.status,
        }
    }

    fn start_at(&mut self, now: Instant) -> Option<TimerSnapshot> {
        self.sync_completion(now);
        if matches!(self.status, TimerStatus::Idle | TimerStatus::Paused)
            && !self.remaining.is_zero()
        {
            self.status = TimerStatus::Running;
            self.started_at = Some(now);
            let snapshot = self.snapshot_at(now);
            self.last_emitted = Some(snapshot);
            return Some(snapshot);
        }
        None
    }

    fn pause_at(&mut self, now: Instant) -> Option<TimerSnapshot> {
        if self.status != TimerStatus::Running {
            return None;
        }
        if self.sync_completion(now) {
            let snapshot = self.snapshot_at(now);
            self.last_emitted = Some(snapshot);
            return Some(snapshot);
        }
        self.remaining = self.remaining_at(now);
        self.started_at = None;
        self.status = TimerStatus::Paused;
        let snapshot = self.snapshot_at(now);
        self.last_emitted = Some(snapshot);
        Some(snapshot)
    }

    fn stop(&mut self) -> TimerSnapshot {
        self.status = TimerStatus::Idle;
        self.remaining = self.configured_duration;
        self.started_at = None;
        let snapshot = TimerSnapshot {
            remaining_seconds: self.configured_duration.as_secs(),
            status: TimerStatus::Idle,
        };
        self.last_emitted = Some(snapshot);
        snapshot
    }

    fn set_duration(&mut self, seconds: u64) -> Result<TimerSnapshot, String> {
        if self.status == TimerStatus::Running {
            return Err("Cannot change duration while timer is running.".into());
        }
        let duration = Duration::from_secs(seconds);
        if duration < MIN_DURATION || duration > MAX_DURATION {
            return Err(format!(
                "Duration must be between {} and {} seconds.",
                MIN_DURATION.as_secs(),
                MAX_DURATION.as_secs()
            ));
        }
        self.configured_duration = duration;
        self.remaining = duration;
        self.started_at = None;
        self.status = TimerStatus::Idle;
        let snapshot = TimerSnapshot {
            remaining_seconds: duration.as_secs(),
            status: TimerStatus::Idle,
        };
        self.last_emitted = Some(snapshot);
        Ok(snapshot)
    }
}

struct TimerState {
    inner: Mutex<TimerInner>,
    changed: Condvar,
}

impl TimerState {
    fn new() -> Self {
        Self {
            inner: Mutex::new(TimerInner::new()),
            changed: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, TimerInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }
}

fn ceil_seconds(duration: Duration) -> u64 {
    if duration.subsec_nanos() == 0 {
        duration.as_secs()
    } else {
        duration.as_secs() + 1
    }
}

fn next_boundary_wait(remaining: Duration) -> Duration {
    let display_secs = ceil_seconds(remaining);
    if display_secs == 0 {
        return Duration::ZERO;
    }
    remaining.saturating_sub(Duration::from_secs(display_secs - 1))
}

fn emit_update(app: &AppHandle, snapshot: TimerSnapshot) {
    let _ = app.emit(TIMER_UPDATE_EVENT, snapshot);
}

fn spawn_ticker(state: Arc<TimerState>, app: AppHandle) {
    thread::spawn(move || {
        loop {
            let maybe_emit = {
                let mut inner = state.lock();
                loop {
                    if inner.status != TimerStatus::Running {
                        inner = state.changed.wait(inner).unwrap_or_else(|e| e.into_inner());
                        continue;
                    }

                    let now = Instant::now();
                    let snapshot = inner.snapshot_at(now);

                    if inner.last_emitted != Some(snapshot) {
                        inner.last_emitted = Some(snapshot);
                        break Some(snapshot);
                    }

                    let wait_for = next_boundary_wait(inner.remaining_at(now));
                    let (guard, _) = state
                        .changed
                        .wait_timeout(inner, wait_for)
                        .unwrap_or_else(|e| e.into_inner());
                    inner = guard;
                }
            };

            if let Some(snapshot) = maybe_emit {
                emit_update(&app, snapshot);
            }
        }
    });
}

#[tauri::command]
fn get_timer_state(state: State<'_, Arc<TimerState>>) -> TimerSnapshot {
    state.lock().snapshot_at(Instant::now())
}

#[tauri::command]
fn start_timer(app: AppHandle, state: State<'_, Arc<TimerState>>) -> TimerSnapshot {
    let (changed, snapshot) = {
        let mut inner = state.lock();
        let now = Instant::now();
        match inner.start_at(now) {
            Some(snapshot) => (true, snapshot),
            None => (false, inner.snapshot_at(now)),
        }
    };

    if changed {
        state.changed.notify_all();
        emit_update(&app, snapshot);
    }

    snapshot
}

#[tauri::command]
fn pause_timer(app: AppHandle, state: State<'_, Arc<TimerState>>) -> TimerSnapshot {
    let (changed, snapshot) = {
        let mut inner = state.lock();
        let now = Instant::now();
        match inner.pause_at(now) {
            Some(snapshot) => (true, snapshot),
            None => (false, inner.snapshot_at(now)),
        }
    };

    if changed {
        state.changed.notify_all();
        emit_update(&app, snapshot);
    }

    snapshot
}

#[tauri::command]
fn stop_timer(app: AppHandle, state: State<'_, Arc<TimerState>>) -> TimerSnapshot {
    let snapshot = state.lock().stop();
    state.changed.notify_all();
    emit_update(&app, snapshot);
    snapshot
}

#[tauri::command]
fn set_timer_duration(
    app: AppHandle,
    state: State<'_, Arc<TimerState>>,
    seconds: u64,
) -> Result<TimerSnapshot, String> {
    let snapshot = state.lock().set_duration(seconds)?;
    state.changed.notify_all();
    emit_update(&app, snapshot);
    Ok(snapshot)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let timer_state = Arc::new(TimerState::new());
    let ticker_state = Arc::clone(&timer_state);

    tauri::Builder::default()
        .manage(timer_state)
        .setup(move |app| {
            spawn_ticker(ticker_state, app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_timer_state,
            start_timer,
            pause_timer,
            stop_timer,
            set_timer_duration
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ceil_seconds_handles_boundaries() {
        assert_eq!(ceil_seconds(Duration::ZERO), 0);
        assert_eq!(ceil_seconds(Duration::from_nanos(1)), 1);
        assert_eq!(ceil_seconds(Duration::from_millis(999)), 1);
        assert_eq!(ceil_seconds(Duration::from_secs(1)), 1);
        assert_eq!(ceil_seconds(Duration::from_millis(1001)), 2);
        assert_eq!(ceil_seconds(Duration::from_secs(1500)), 1500);
    }

    #[test]
    fn initial_state_is_idle_at_25_minutes() {
        let mut timer = TimerInner::new();
        let snap = timer.snapshot_at(Instant::now());
        assert_eq!(snap.status, TimerStatus::Idle);
        assert_eq!(snap.remaining_seconds, 1500);
    }

    #[test]
    fn start_pause_resume_preserves_subsecond_accuracy() {
        let mut timer = TimerInner::new();
        let t0 = Instant::now();

        let started = timer.start_at(t0).unwrap();
        assert_eq!(started.status, TimerStatus::Running);
        assert_eq!(started.remaining_seconds, 1500);

        // After 600ms, display is still 25:00.
        let t1 = t0 + Duration::from_millis(600);
        assert_eq!(timer.snapshot_at(t1).remaining_seconds, 1500);

        // Pause at 600ms; remaining is 1499.4s.
        let paused = timer.pause_at(t1).unwrap();
        assert_eq!(paused.status, TimerStatus::Paused);
        assert_eq!(paused.remaining_seconds, 1500);

        // Time passing while paused must not reduce remaining time.
        let t2 = t1 + Duration::from_secs(10);
        assert_eq!(timer.snapshot_at(t2).remaining_seconds, 1500);

        // Resume and advance 400ms (1.0s active total) -> ticks to 24:59.
        let resumed = timer.start_at(t2).unwrap();
        assert_eq!(resumed.status, TimerStatus::Running);
        let t3 = t2 + Duration::from_millis(400);
        assert_eq!(timer.snapshot_at(t3).remaining_seconds, 1499);
    }

    #[test]
    fn finishes_automatically_at_zero() {
        let mut timer = TimerInner::new();
        let t0 = Instant::now();
        timer.start_at(t0);

        let before_zero = t0 + Duration::from_secs(1499) + Duration::from_millis(500);
        let snap = timer.snapshot_at(before_zero);
        assert_eq!(snap.status, TimerStatus::Running);
        assert_eq!(snap.remaining_seconds, 1);

        let after_zero = t0 + Duration::from_secs(1505);
        let finished = timer.snapshot_at(after_zero);
        assert_eq!(finished.status, TimerStatus::Finished);
        assert_eq!(finished.remaining_seconds, 0);

        // Start is ignored while finished until stopped.
        assert!(timer.start_at(after_zero).is_none());
    }

    #[test]
    fn stop_resets_from_any_state() {
        let mut timer = TimerInner::new();
        let t0 = Instant::now();

        timer.start_at(t0);
        let stopped_from_running = timer.stop();
        assert_eq!(stopped_from_running.status, TimerStatus::Idle);
        assert_eq!(stopped_from_running.remaining_seconds, 1500);

        timer.start_at(t0);
        timer.pause_at(t0 + Duration::from_secs(30));
        let stopped_from_paused = timer.stop();
        assert_eq!(stopped_from_paused.status, TimerStatus::Idle);
        assert_eq!(stopped_from_paused.remaining_seconds, 1500);

        timer.start_at(t0);
        let _ = timer.snapshot_at(t0 + Duration::from_secs(1500));
        let stopped_from_finished = timer.stop();
        assert_eq!(stopped_from_finished.status, TimerStatus::Idle);
        assert_eq!(stopped_from_finished.remaining_seconds, 1500);
    }

    #[test]
    fn next_boundary_wait_aligns_to_whole_seconds() {
        assert_eq!(
            next_boundary_wait(Duration::from_millis(1499_400)),
            Duration::from_millis(400)
        );
        assert_eq!(
            next_boundary_wait(Duration::from_secs(1500)),
            Duration::from_secs(1)
        );
        assert_eq!(
            next_boundary_wait(Duration::from_millis(150)),
            Duration::from_millis(150)
        );
        assert_eq!(next_boundary_wait(Duration::ZERO), Duration::ZERO);
    }

    #[test]
    fn pause_at_zero_marks_finished_and_repeated_controls_are_idempotent() {
        let mut timer = TimerInner::new();
        let t0 = Instant::now();

        assert!(timer.pause_at(t0).is_none());
        assert!(timer.start_at(t0).is_some());
        assert!(timer.start_at(t0 + Duration::from_secs(1)).is_none());

        let finished = timer.pause_at(t0 + DEFAULT_DURATION).unwrap();
        assert_eq!(finished.status, TimerStatus::Finished);
        assert_eq!(finished.remaining_seconds, 0);
        assert!(timer.pause_at(t0 + DEFAULT_DURATION).is_none());
    }

    #[test]
    fn custom_duration_updates_timer_and_stop_target() {
        let mut timer = TimerInner::new();
        let t0 = Instant::now();

        let updated = timer.set_duration(90).unwrap();
        assert_eq!(updated.status, TimerStatus::Idle);
        assert_eq!(updated.remaining_seconds, 90);

        timer.start_at(t0);
        assert!(timer.set_duration(60).is_err());

        let snap = timer.snapshot_at(t0 + Duration::from_secs(30));
        assert_eq!(snap.remaining_seconds, 60);

        let stopped = timer.stop();
        assert_eq!(stopped.status, TimerStatus::Idle);
        assert_eq!(stopped.remaining_seconds, 90);

        timer.start_at(t0);
        timer.pause_at(t0 + Duration::from_secs(10));
        let reset_while_paused = timer.set_duration(12 * 60).unwrap();
        assert_eq!(reset_while_paused.status, TimerStatus::Idle);
        assert_eq!(reset_while_paused.remaining_seconds, 720);

        assert!(timer.set_duration(0).is_err());
        assert!(timer.set_duration(MAX_DURATION.as_secs() + 1).is_err());
    }
}
