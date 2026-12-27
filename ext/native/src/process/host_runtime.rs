//! Shared multi-thread Tokio runtime registration and cooperative cancellation token.

use anyhow::Result;
use std::sync::Mutex;
use tokio::{
    runtime::{Builder, Handle, Runtime, RuntimeFlavor},
    sync::watch,
};

struct RegisteredHost {
    handle: Handle,
    sentinel: tokio::task::JoinHandle<()>,
}

impl RegisteredHost {
    fn try_new(handle: Handle) -> Option<Self> {
        if handle.runtime_flavor() != RuntimeFlavor::MultiThread {
            return None;
        }
        let sentinel = handle.spawn(std::future::pending::<()>());
        if sentinel.is_finished() {
            return None;
        }
        Some(Self { handle, sentinel })
    }

    fn is_alive(&self) -> bool {
        !self.sentinel.is_finished()
    }
}

impl Drop for RegisteredHost {
    fn drop(&mut self) {
        self.sentinel.abort();
    }
}

struct RuntimeState {
    host: Option<RegisteredHost>,
    fallback: Option<Runtime>,
}

impl RuntimeState {
    const fn new() -> Self {
        Self {
            host: None,
            fallback: None,
        }
    }

    fn has_live_runtime(&mut self) -> bool {
        if let Some(host) = &self.host {
            if host.is_alive() {
                return true;
            }
            self.host = None;
        }
        self.fallback.is_some()
    }

    fn live_handle(&mut self) -> Option<Handle> {
        if let Some(host) = &self.host {
            if host.is_alive() {
                return Some(host.handle.clone());
            }
            self.host = None;
        }
        self.fallback.as_ref().map(|rt| rt.handle().clone())
    }
}

impl Drop for RuntimeState {
    fn drop(&mut self) {
        if let Some(rt) = self.fallback.take()
            && Handle::try_current().is_ok()
        {
            rt.shutdown_background();
        }
    }
}

pub(crate) struct RuntimeSlot {
    state: Mutex<RuntimeState>,
}

impl RuntimeSlot {
    pub(crate) const fn new() -> Self {
        Self {
            state: Mutex::new(RuntimeState::new()),
        }
    }

    pub(crate) fn register(&self, handle: Handle) -> bool {
        if handle.runtime_flavor() != RuntimeFlavor::MultiThread {
            return false;
        }
        let mut state = self.state.lock().expect("shared runtime lock poisoned");
        if state.has_live_runtime() {
            return false;
        }
        let Some(host) = RegisteredHost::try_new(handle) else {
            return false;
        };
        state.host = Some(host);
        true
    }

    pub(crate) fn runtime(&self) -> Result<Handle> {
        self.runtime_with(|| Builder::new_multi_thread().enable_all().build())
    }

    fn runtime_with(&self, build: impl FnOnce() -> std::io::Result<Runtime>) -> Result<Handle> {
        let mut state = self.state.lock().expect("shared runtime lock poisoned");
        if let Some(handle) = state.live_handle() {
            return Ok(handle);
        }
        let rt = build().map_err(|e| anyhow::anyhow!("启动 CLI 运行时: {e}"))?;
        let handle = rt.handle().clone();
        state.fallback = Some(rt);
        Ok(handle)
    }
}

static SHARED_RUNTIME: RuntimeSlot = RuntimeSlot::new();

pub(crate) fn register_host_runtime(handle: Handle) -> bool {
    SHARED_RUNTIME.register(handle)
}

pub(crate) fn runtime() -> Result<Handle> {
    SHARED_RUNTIME.runtime()
}

#[derive(Clone, Debug, Default)]
pub struct Cancellation(watch::Sender<bool>);

impl Cancellation {
    pub fn same_channel(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }

    pub fn cancel(&self) {
        self.0.send_replace(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.0.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.0.subscribe();
        rx.wait_for(|cancelled| *cancelled)
            .await
            .expect("sender is borrowed");
    }
}
