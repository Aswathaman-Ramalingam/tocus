import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

type TimerStatus = "idle" | "running" | "paused" | "finished";

interface TimerSnapshot {
  remainingSeconds: number;
  status: TimerStatus;
}

const TIMER_UPDATE_EVENT = "timer-update";
const MIN_DURATION_SECONDS = 1;
const MAX_DURATION_SECONDS = 99 * 60 + 59;

function formatTime(totalSeconds: number): string {
  const safeSeconds = Math.max(0, Math.floor(totalSeconds));
  const minutes = Math.floor(safeSeconds / 60);
  const seconds = safeSeconds % 60;
  return `${String(minutes).padStart(2, "0")}:${String(seconds).padStart(2, "0")}`;
}

function parseDurationInput(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) {
    return null;
  }

  let totalSeconds: number;
  if (/^\d+$/.test(trimmed)) {
    totalSeconds = Number.parseInt(trimmed, 10) * 60;
  } else {
    const match = /^(\d{1,2}):(\d{1,2})$/.exec(trimmed);
    if (!match) {
      return null;
    }
    const minutes = Number.parseInt(match[1], 10);
    const seconds = Number.parseInt(match[2], 10);
    if (seconds >= 60) {
      return null;
    }
    totalSeconds = minutes * 60 + seconds;
  }

  if (
    totalSeconds < MIN_DURATION_SECONDS ||
    totalSeconds > MAX_DURATION_SECONDS
  ) {
    return null;
  }
  return totalSeconds;
}

async function init(): Promise<void> {
  const panelEl = document.querySelector<HTMLElement>("#timer-panel");
  const timerEl = document.querySelector<HTMLButtonElement>("#timer-display");
  const inputEl = document.querySelector<HTMLInputElement>("#timer-input");
  const startBtn = document.querySelector<HTMLButtonElement>("#start-btn");
  const pauseBtn = document.querySelector<HTMLButtonElement>("#pause-btn");
  const stopBtn = document.querySelector<HTMLButtonElement>("#stop-btn");

  if (!panelEl || !timerEl || !inputEl || !startBtn || !pauseBtn || !stopBtn) {
    return;
  }

  let currentSnapshot: TimerSnapshot = {
    remainingSeconds: 25 * 60,
    status: "idle",
  };
  let isEditing = false;
  let initialInputValue = "";
  let pendingCommit: Promise<void> | null = null;
  let commitSeq = 0;

  const closeEditor = (): void => {
    isEditing = false;
    inputEl.hidden = true;
    timerEl.hidden = false;
  };

  const render = (snapshot: TimerSnapshot): void => {
    currentSnapshot = snapshot;
    timerEl.textContent = formatTime(snapshot.remainingSeconds);
    timerEl.disabled = snapshot.status === "running";
    panelEl.dataset.status = snapshot.status;

    if (snapshot.status === "running" && isEditing) {
      closeEditor();
    }

    startBtn.disabled = snapshot.status !== "idle";
    pauseBtn.textContent = snapshot.status === "paused" ? "Resume" : "Pause";
    pauseBtn.disabled =
      snapshot.status !== "running" && snapshot.status !== "paused";
    stopBtn.disabled = snapshot.status === "idle";
  };

  const openEditor = (): void => {
    if (currentSnapshot.status === "running" || isEditing) {
      return;
    }
    isEditing = true;
    initialInputValue = formatTime(currentSnapshot.remainingSeconds);
    inputEl.value = initialInputValue;
    timerEl.hidden = true;
    inputEl.hidden = false;
    inputEl.focus();
    inputEl.select();
  };

  const commitEditor = (): Promise<void> => {
    if (!isEditing) {
      return Promise.resolve();
    }
    const rawValue = inputEl.value.trim();
    const unchanged = rawValue === initialInputValue;
    const parsed = parseDurationInput(rawValue);
    closeEditor();

    if (unchanged || parsed === null) {
      return Promise.resolve();
    }

    const seq = ++commitSeq;
    const commit = (async () => {
      try {
        const snapshot = await invoke<TimerSnapshot>("set_timer_duration", {
          seconds: parsed,
        });
        render(snapshot);
      } catch {
        render(currentSnapshot);
      } finally {
        if (commitSeq === seq) {
          pendingCommit = null;
        }
      }
    })();

    pendingCommit = commit;
    return commit;
  };

  const runCommand = async (command: string): Promise<void> => {
    if (pendingCommit) {
      await pendingCommit;
    }
    const snapshot = await invoke<TimerSnapshot>(command);
    render(snapshot);
  };

  // Subscribe before fetching initial state so no transition is missed.
  await listen<TimerSnapshot>(TIMER_UPDATE_EVENT, (event) => {
    render(event.payload);
  });

  timerEl.addEventListener("click", openEditor);
  inputEl.addEventListener("keydown", (event) => {
    if (event.key === "Enter") {
      event.preventDefault();
      void commitEditor();
    } else if (event.key === "Escape") {
      event.preventDefault();
      closeEditor();
      timerEl.focus();
    }
  });
  inputEl.addEventListener("blur", () => {
    void commitEditor();
  });

  startBtn.addEventListener("click", () => {
    void runCommand("start_timer");
  });
  pauseBtn.addEventListener("click", () => {
    const command =
      currentSnapshot.status === "paused" ? "start_timer" : "pause_timer";
    void runCommand(command);
  });
  stopBtn.addEventListener("click", () => {
    void runCommand("stop_timer");
  });

  await runCommand("get_timer_state");
}

window.addEventListener("DOMContentLoaded", () => {
  void init();
});
