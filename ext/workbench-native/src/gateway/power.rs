#[cfg(windows)]
mod platform {
    use std::{
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
        sync::Mutex,
    };
    use windows_sys::Win32::{
        Foundation::INVALID_HANDLE_VALUE,
        System::{
            Power::{
                PowerClearRequest, PowerCreateRequest, PowerRequestSystemRequired, PowerSetRequest,
            },
            Threading::{POWER_REQUEST_CONTEXT_SIMPLE_STRING, REASON_CONTEXT, REASON_CONTEXT_0},
        },
    };

    const POWER_REQUEST_CONTEXT_VERSION: u32 = 0;

    struct PowerHandle {
        handle: OwnedHandle,
        active: bool,
    }

    impl PowerHandle {
        fn acquire() -> anyhow::Result<Self> {
            let mut reason: Vec<u16> = "Avalonz remote gateway\0".encode_utf16().collect();
            let context = REASON_CONTEXT {
                Version: POWER_REQUEST_CONTEXT_VERSION,
                Flags: POWER_REQUEST_CONTEXT_SIMPLE_STRING,
                Reason: REASON_CONTEXT_0 {
                    SimpleReasonString: reason.as_mut_ptr(),
                },
            };
            // SAFETY: `context` points to a valid null-terminated UTF-16 string for the
            // duration of the call, and `PowerCreateRequest` copies it synchronously.
            let raw = unsafe { PowerCreateRequest(&context) };
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                return Err(std::io::Error::last_os_error().into());
            }
            // SAFETY: `raw` is a newly created, valid kernel handle owned exclusively here.
            let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
            // SAFETY: `handle` is a valid power request handle and `PowerRequestSystemRequired`
            // is a documented `POWER_REQUEST_TYPE`.
            if unsafe { PowerSetRequest(handle.as_raw_handle(), PowerRequestSystemRequired) } == 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            Ok(Self {
                handle,
                active: true,
            })
        }

        fn release(mut self) -> anyhow::Result<()> {
            if self.active {
                // SAFETY: `self.handle` is a valid power request handle with an active
                // `PowerRequestSystemRequired` request.
                let ok = unsafe {
                    PowerClearRequest(self.handle.as_raw_handle(), PowerRequestSystemRequired)
                };
                self.active = false;
                if ok == 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
            }
            Ok(())
        }
    }

    impl Drop for PowerHandle {
        fn drop(&mut self) {
            if self.active {
                // SAFETY: `self.handle` is a valid power request handle with an active
                // `PowerRequestSystemRequired` request.
                unsafe {
                    PowerClearRequest(self.handle.as_raw_handle(), PowerRequestSystemRequired);
                }
                self.active = false;
            }
        }
    }

    /// Thread-agnostic RAII guard holding a Win32 `PowerRequestSystemRequired` request.
    pub struct PowerGuard {
        handle: Mutex<Option<PowerHandle>>,
    }

    impl PowerGuard {
        pub const fn new() -> Self {
            Self {
                handle: Mutex::new(None),
            }
        }

        pub fn set(&self, required: bool) -> anyhow::Result<()> {
            let mut guard = self.handle.lock().expect("power guard lock poisoned");
            if required {
                if guard.is_none() {
                    *guard = Some(PowerHandle::acquire()?);
                }
                Ok(())
            } else if let Some(handle) = guard.take() {
                handle.release()
            } else {
                Ok(())
            }
        }
    }

    impl Default for PowerGuard {
        fn default() -> Self {
            Self::new()
        }
    }

    impl Drop for PowerGuard {
        fn drop(&mut self) {
            let slot = self
                .handle
                .get_mut()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            drop(slot.take());
        }
    }
}

#[cfg(not(windows))]
mod platform {
    /// No-op sleep-prevention guard on non-Windows platforms.
    #[derive(Default)]
    pub struct PowerGuard;

    impl PowerGuard {
        pub const fn new() -> Self {
            Self
        }

        pub fn set(&self, required: bool) -> anyhow::Result<()> {
            anyhow::ensure!(!required, "此平台不支持防睡眠");
            Ok(())
        }
    }
}

pub(super) use platform::PowerGuard;

const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PowerGuard>();
};
