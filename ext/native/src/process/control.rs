//! Worker task control channels and native hot-turn interruption primitives.

use super::host_runtime::Cancellation;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::sync::Mutex;
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TaskRunError {
    NotStarted,
    RecheckStop,
}

impl std::fmt::Display for TaskRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotStarted => "任务轮次未启动",
            Self::RecheckStop => "执行者仍需停止核验",
        })
    }
}

impl std::error::Error for TaskRunError {}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct StopTarget {
    pub(crate) thread: String,
    pub(crate) turn_id: Option<String>,
    pub(crate) instance: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TaskInstruction {
    Append { prompt: String, images: Vec<String> },
    AppendBoard { prompt: String },
    Interrupt,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TaskControlEvent {
    Appended,
    Deferred,
    WaitingForStop,
    StopConfirmed,
    StopUnconfirmed,
}

pub(crate) struct TaskReceipt {
    cancel: Cancellation,
    events: mpsc::UnboundedReceiver<TaskControlEvent>,
}

impl TaskReceipt {
    pub(crate) fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    pub(crate) async fn recv(&mut self) -> Option<TaskControlEvent> {
        // User cancellation also wins over a stop confirmation already in the queue.
        tokio::select! {
            biased;
            _ = self.cancel.cancelled() => None,
            event = self.events.recv() => event.filter(|_| !self.is_cancelled()),
        }
    }
}

struct TaskCommand {
    instruction: TaskInstruction,
    events: mpsc::UnboundedSender<TaskControlEvent>,
}

pub(crate) struct TaskControlSender(mpsc::UnboundedSender<TaskCommand>);

impl TaskControlSender {
    pub(crate) fn notify(
        &self,
        instruction: TaskInstruction,
        cancel: &Cancellation,
    ) -> Option<TaskReceipt> {
        if cancel.is_cancelled() {
            return None;
        }
        let (events, rx) = mpsc::unbounded_channel();
        self.0
            .send(TaskCommand {
                instruction,
                events,
            })
            .ok()?;
        Some(TaskReceipt {
            cancel: cancel.clone(),
            events: rx,
        })
    }
}

type StopRecorder = Box<dyn Fn(&StopTarget, Option<TaskControlEvent>) -> Result<()> + Send + Sync>;

pub(crate) struct TaskControl {
    target: Option<StopTarget>,
    recorder: Option<StopRecorder>,
    board: bool,
    cancel: Cancellation,
    commands: Option<mpsc::UnboundedReceiver<TaskCommand>>,
    pending: Option<mpsc::UnboundedSender<TaskControlEvent>>,
}

impl TaskControl {
    pub(crate) fn channel(cancel: &Cancellation) -> (TaskControlSender, Self) {
        let (tx, commands) = mpsc::unbounded_channel();
        let control = Self {
            cancel: cancel.clone(),
            commands: Some(commands),
            target: None,
            recorder: None,
            board: false,
            pending: None,
        };
        (TaskControlSender(tx), control)
    }

    pub(crate) fn record_stops(&mut self, recorder: StopRecorder) {
        self.recorder = Some(recorder);
    }

    pub(crate) fn set_stop_target(&mut self, target: StopTarget) {
        self.target = Some(target);
        self.record_stop(None);
    }

    fn record_stop(&self, event: Option<TaskControlEvent>) {
        if let (Some(record), Some(target)) = (&self.recorder, &self.target)
            && let Err(error) = record(target, event)
        {
            log::error!("保存任务停止目标失败: {error:#}");
        }
    }

    pub(crate) async fn recv(&mut self) -> Option<TaskInstruction> {
        let commands = self.commands.as_mut()?;
        if self.pending.is_some() {
            return None;
        }
        let command = tokio::select! {
            biased;
            _ = self.cancel.cancelled() => return None,
            command = commands.recv() => command?,
        };
        if self.cancel.is_cancelled() || commands.is_closed() {
            return None;
        }
        self.board = matches!(command.instruction, TaskInstruction::AppendBoard { .. });
        self.pending = Some(command.events);
        Some(command.instruction)
    }

    pub(crate) fn report(&mut self, event: TaskControlEvent) {
        let Some(events) = &self.pending else {
            return;
        };
        if self.cancel.is_cancelled() {
            return;
        }
        let event = match event {
            TaskControlEvent::WaitingForStop if self.board => TaskControlEvent::Deferred,
            other => other,
        };
        match (self.commands.is_some(), event) {
            (true, TaskControlEvent::WaitingForStop) => {
                // End this attempt's input stream and release all queued receipts.
                self.record_stop(Some(event));
                self.commands = None;
            }
            (true, TaskControlEvent::Appended | TaskControlEvent::Deferred)
            | (false, TaskControlEvent::StopUnconfirmed) => {}
            (false, TaskControlEvent::StopConfirmed) => self.record_stop(Some(event)),
            _ => return,
        }
        let _ = events.send(event);
        if !matches!(
            event,
            TaskControlEvent::WaitingForStop | TaskControlEvent::StopUnconfirmed
        ) {
            self.pending = None;
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NativeTurnCommand {
    Interrupt,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) struct NativeTurnRequest {
    pub(crate) config: crate::AgentConfig,
    pub(crate) prompt: String,
    pub(crate) system_prompt: Option<String>,
    pub(crate) schema: Option<String>,
    pub(crate) images: Vec<String>,
}

#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum NativeTurnOutcome {
    Completed {
        reply: String,
        message_id: Option<String>,
    },
    Interrupted {
        partial_reply: String,
        confirmed: bool,
        transmitted: bool,
    },
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub(crate) enum NativeNextTurn {
    Continue(NativeTurnRequest),
    Stop,
}

struct NativeTurnControlState {
    pending: Option<NativeTurnCommand>,
    closed: bool,
}

struct NativeTurnControlInner {
    state: Mutex<NativeTurnControlState>,
    notify: tokio::sync::Notify,
}

#[allow(dead_code)]
#[derive(Clone)]
pub(crate) struct NativeTurnControlSender(std::sync::Arc<NativeTurnControlInner>);

impl std::fmt::Debug for NativeTurnControlSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self
            .0
            .state
            .lock()
            .expect("native turn control lock poisoned");
        f.debug_struct("NativeTurnControlSender")
            .field("pending", &state.pending)
            .field("closed", &state.closed)
            .finish()
    }
}

#[allow(dead_code)]
impl NativeTurnControlSender {
    pub(crate) fn send(&self, command: NativeTurnCommand) -> bool {
        let mut state = self
            .0
            .state
            .lock()
            .expect("native turn control lock poisoned");
        if state.closed {
            return false;
        }
        state.pending = Some(command);
        drop(state);
        self.0.notify.notify_waiters();
        true
    }

    pub(crate) fn interrupt(&self) -> bool {
        self.send(NativeTurnCommand::Interrupt)
    }

    pub(crate) fn clear_pending(&self) {
        self.0
            .state
            .lock()
            .expect("native turn control lock poisoned")
            .pending = None;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.0
            .state
            .lock()
            .expect("native turn control lock poisoned")
            .closed
    }
}

pub(crate) struct NativeTurnControl {
    inner: std::sync::Arc<NativeTurnControlInner>,
}

impl std::fmt::Debug for NativeTurnControl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self
            .inner
            .state
            .lock()
            .expect("native turn control lock poisoned");
        f.debug_struct("NativeTurnControl")
            .field("pending", &state.pending)
            .field("closed", &state.closed)
            .finish()
    }
}

#[allow(dead_code)]
impl NativeTurnControl {
    pub(crate) fn channel() -> (NativeTurnControlSender, Self) {
        let inner = std::sync::Arc::new(NativeTurnControlInner {
            state: Mutex::new(NativeTurnControlState {
                pending: None,
                closed: false,
            }),
            notify: tokio::sync::Notify::new(),
        });
        (
            NativeTurnControlSender(std::sync::Arc::clone(&inner)),
            Self { inner },
        )
    }

    pub(crate) fn take_pending(&mut self) -> Option<NativeTurnCommand> {
        self.inner
            .state
            .lock()
            .expect("native turn control lock poisoned")
            .pending
            .take()
    }

    pub(crate) fn clear_pending(&mut self) {
        let _ = self.take_pending();
    }

    pub(crate) async fn recv(&mut self) -> Option<NativeTurnCommand> {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register before inspecting pending state so concurrent interrupts are never lost.
            notified.as_mut().enable();
            {
                let mut state = self
                    .inner
                    .state
                    .lock()
                    .expect("native turn control lock poisoned");
                if let Some(command) = state.pending.take() {
                    return Some(command);
                }
                if state.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

impl Drop for NativeTurnControl {
    fn drop(&mut self) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("native turn control lock poisoned");
        state.closed = true;
        state.pending = None;
        drop(state);
        self.inner.notify.notify_waiters();
    }
}
