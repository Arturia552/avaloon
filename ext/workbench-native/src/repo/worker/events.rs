//! Asynchronous batched timeline event writer for running worker attempts.

use super::super::*;

const WORKER_BATCH_LIMIT: usize = 32;
pub(super) const WORKER_EVENT_CHANNEL_CAPACITY: usize = 256;
const WORKER_BATCH_FLUSH_DELAY: std::time::Duration = std::time::Duration::from_millis(25);

enum WorkerEventMessage {
    Event(Value),
}

fn is_immediate_worker_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some("thread" | "session_config" | "usage" | "turn_received")
    )
}

fn is_silent_worker_event(event: &Value) -> bool {
    matches!(
        event["kind"].as_str(),
        Some("thread" | "session_config" | "usage")
    )
}

pub(super) struct WorkerEvents;

#[derive(Default)]
struct WorkerEventSendState {
    overflow: std::collections::VecDeque<WorkerEventMessage>,
    draining: bool,
}

pub(super) struct WorkerEventSender {
    state: Arc<std::sync::Mutex<WorkerEventSendState>>,
    tx: tokio::sync::mpsc::Sender<WorkerEventMessage>,
    runtime: tokio::runtime::Handle,
}

pub(super) struct WorkerEventWriter {
    handle: tokio::task::JoinHandle<Result<()>>,
}

impl WorkerEvents {
    pub(super) fn spawn<F>(
        state: Arc<State>,
        root: String,
        cancel_on_error: Option<Cancellation>,
        save: F,
    ) -> (WorkerEventSender, WorkerEventWriter)
    where
        F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
    {
        Self::spawn_with(
            state,
            root,
            cancel_on_error,
            save,
            WORKER_EVENT_CHANNEL_CAPACITY,
            WORKER_BATCH_FLUSH_DELAY,
        )
    }

    pub(super) fn spawn_with<F>(
        state: Arc<State>,
        root: String,
        cancel_on_error: Option<Cancellation>,
        save: F,
        capacity: usize,
        flush_delay: std::time::Duration,
    ) -> (WorkerEventSender, WorkerEventWriter)
    where
        F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
    {
        let runtime = tokio::runtime::Handle::current();
        let (tx, rx) = tokio::sync::mpsc::channel(capacity.max(1));
        let handle = tokio::spawn(run_worker_event_writer(
            state,
            root,
            cancel_on_error,
            save,
            rx,
            flush_delay,
        ));
        (
            WorkerEventSender {
                state: Arc::default(),
                tx,
                runtime,
            },
            WorkerEventWriter { handle },
        )
    }
}

async fn drain_worker_event_overflow(
    state: Arc<std::sync::Mutex<WorkerEventSendState>>,
    tx: tokio::sync::mpsc::Sender<WorkerEventMessage>,
) {
    loop {
        let Ok(permit) = tx.reserve().await else {
            let mut st = state.lock().expect("worker event queue poisoned");
            st.overflow.clear();
            st.draining = false;
            return;
        };
        let mut st = state.lock().expect("worker event queue poisoned");
        let Some(next) = st.overflow.pop_front() else {
            st.draining = false;
            return;
        };
        permit.send(next);
        if st.overflow.is_empty() {
            st.draining = false;
            return;
        }
    }
}

impl WorkerEventSender {
    fn enqueue(&self, msg: WorkerEventMessage) {
        let mut st = self.state.lock().expect("worker event queue poisoned");
        if !st.draining && st.overflow.is_empty() {
            match self.tx.try_send(msg) {
                Ok(()) | Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => return,
                Err(tokio::sync::mpsc::error::TrySendError::Full(msg)) => {
                    st.overflow.push_back(msg);
                }
            }
        } else {
            st.overflow.push_back(msg);
        }
        if !st.draining {
            st.draining = true;
            let state = Arc::clone(&self.state);
            let tx = self.tx.clone();
            self.runtime.spawn(drain_worker_event_overflow(state, tx));
        }
    }

    pub(super) fn push(&self, event: Value) {
        if skip_agent_event(&event) {
            return;
        }
        self.enqueue(WorkerEventMessage::Event(event));
    }
}

impl WorkerEventWriter {
    pub(super) async fn finish(self) -> Result<()> {
        self.handle
            .await
            .map_err(|err| anyhow::anyhow!("worker 事件写入任务异常终止: {err}"))?
    }
}

pub(super) async fn run_with_worker_events<T, Fut>(
    sender: WorkerEventSender,
    writer: WorkerEventWriter,
    run: impl FnOnce(WorkerEventSender) -> Fut,
) -> (T, Result<()>)
where
    Fut: std::future::Future<Output = T>,
{
    let reply = run(sender).await;
    let write_result = writer.finish().await;
    (reply, write_result)
}

async fn flush_worker_batch<F>(
    state: &Arc<State>,
    root: &str,
    cancel_on_error: Option<&Cancellation>,
    save: &mut Option<F>,
    batch: &mut Vec<Value>,
) -> Result<()>
where
    F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
{
    if batch.is_empty() {
        return Ok(());
    }
    let silent = is_silent_worker_event(&batch[0]);
    let mut events = std::mem::take(batch);
    let mut save_fn = save.take().expect("worker event save callback");
    let state = Arc::clone(state);
    let root = root.to_owned();
    let outcome = tokio::task::spawn_blocking(move || {
        let write = |db: &Connection| {
            for event in &mut events {
                save_fn(db, event)?;
            }
            Ok(())
        };
        let result = if silent {
            state.write_silent(write)
        } else {
            state.write(&root, write)
        };
        (save_fn, result)
    })
    .await;
    match outcome {
        Ok((save_fn, Ok(()))) => {
            *save = Some(save_fn);
            Ok(())
        }
        Ok((_, Err(err))) => {
            if let Some(cancel) = cancel_on_error {
                cancel.cancel();
            }
            Err(err)
        }
        Err(join_err) => {
            if let Some(cancel) = cancel_on_error {
                cancel.cancel();
            }
            Err(anyhow::anyhow!("worker 事件写入任务异常终止: {join_err}"))
        }
    }
}

async fn run_worker_event_writer<F>(
    state: Arc<State>,
    root: String,
    cancel_on_error: Option<Cancellation>,
    save: F,
    mut rx: tokio::sync::mpsc::Receiver<WorkerEventMessage>,
    flush_delay: std::time::Duration,
) -> Result<()>
where
    F: FnMut(&Connection, &mut Value) -> Result<()> + Send + 'static,
{
    let mut save = Some(save);
    let mut pending = Vec::with_capacity(WORKER_BATCH_LIMIT);
    let flush_timer = tokio::time::sleep(std::time::Duration::ZERO);
    tokio::pin!(flush_timer);
    let mut timer_armed = false;

    let result: Result<()> = async {
        loop {
            let msg = tokio::select! {
                biased;
                msg = rx.recv() => msg,
                _ = &mut flush_timer, if timer_armed => {
                    timer_armed = false;
                    flush_worker_batch(
                        &state,
                        &root,
                        cancel_on_error.as_ref(),
                        &mut save,
                        &mut pending,
                    )
                    .await?;
                    continue;
                }
            };
            let Some(msg) = msg else {
                flush_worker_batch(
                    &state,
                    &root,
                    cancel_on_error.as_ref(),
                    &mut save,
                    &mut pending,
                )
                .await?;
                return Ok(());
            };
            match msg {
                WorkerEventMessage::Event(mut event) => {
                    if is_immediate_worker_event(&event) {
                        timer_armed = false;
                        flush_worker_batch(
                            &state,
                            &root,
                            cancel_on_error.as_ref(),
                            &mut save,
                            &mut pending,
                        )
                        .await?;
                        pending.push(event);
                        flush_worker_batch(
                            &state,
                            &root,
                            cancel_on_error.as_ref(),
                            &mut save,
                            &mut pending,
                        )
                        .await?;
                    } else {
                        if let Some(obj) = event.as_object_mut() {
                            obj.remove("update");
                        }
                        if pending.is_empty() {
                            flush_timer
                                .as_mut()
                                .reset(tokio::time::Instant::now() + flush_delay);
                            timer_armed = true;
                        }
                        pending.push(event);
                        if pending.len() == WORKER_BATCH_LIMIT {
                            timer_armed = false;
                            flush_worker_batch(
                                &state,
                                &root,
                                cancel_on_error.as_ref(),
                                &mut save,
                                &mut pending,
                            )
                            .await?;
                        }
                    }
                }
            }
        }
    }
    .await;

    if result.is_err() {
        rx.close();
    }
    result
}
