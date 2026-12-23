//! A program that runs as a Windows service and does nothing else: it
//! tells the service manager that it runs, waits to be told to stop, and
//! says that it has stopped.
//!
//! It is what a `windows-service` item is tried with on a Windows machine,
//! where a plan makes a service from it, starts it and takes it back: no
//! program of Windows's own may stand as a service of another name.
//! `docs/contributing.md`, "On Windows", says how it is built.
//!
//! Started any other way than by the service manager it prints why it
//! does nothing and exits 1.

#[cfg(windows)]
mod service {
    use std::{
        ffi::c_void,
        ptr,
        sync::{
            Condvar, Mutex,
            atomic::{AtomicPtr, Ordering},
        },
    };

    use windows_sys::Win32::{
        Foundation::{ERROR_CALL_NOT_IMPLEMENTED, GetLastError, NO_ERROR},
        System::Services::{
            RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_STOP, SERVICE_CONTROL_INTERROGATE,
            SERVICE_CONTROL_STOP, SERVICE_RUNNING, SERVICE_STATUS, SERVICE_STOP_PENDING,
            SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
            StartServiceCtrlDispatcherW,
        },
    };

    /// The handle the service manager takes this service's status by.
    static STATUS_TO: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());

    /// Whether the service manager has told the service to stop.
    static TOLD_TO_STOP: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

    /// Tell the service manager that the service is in `state`.
    fn say(state: u32) {
        let status = SERVICE_STATUS {
            dwServiceType: SERVICE_WIN32_OWN_PROCESS,
            dwCurrentState: state,
            dwControlsAccepted: match state {
                SERVICE_RUNNING => SERVICE_ACCEPT_STOP,
                _ => 0,
            },
            dwWin32ExitCode: NO_ERROR,
            dwServiceSpecificExitCode: 0,
            dwCheckPoint: 0,
            dwWaitHint: 0,
        };
        // SAFETY: the handle is the one the service manager gave this
        // service, and `status` lives through the call.
        unsafe { SetServiceStatus(STATUS_TO.load(Ordering::SeqCst), &raw const status) };
    }

    /// What the service manager asks of the service: to stop, or to say
    /// how it stands.
    unsafe extern "system" fn told(
        control: u32,
        _event: u32,
        _data: *mut c_void,
        _context: *mut c_void,
    ) -> u32 {
        match control {
            SERVICE_CONTROL_STOP => {
                say(SERVICE_STOP_PENDING);
                let (told, wake) = &TOLD_TO_STOP;
                *told.lock().expect("no holder of the lock panics") = true;
                wake.notify_all();
                NO_ERROR
            }
            SERVICE_CONTROL_INTERROGATE => NO_ERROR,
            _ => ERROR_CALL_NOT_IMPLEMENTED,
        }
    }

    /// The service itself, on the thread the service manager's dispatcher
    /// starts for it. Its first argument is the name it was made under.
    unsafe extern "system" fn run(count: u32, arguments: *mut *mut u16) {
        if count == 0 || arguments.is_null() {
            return;
        }
        // SAFETY: the dispatcher hands `count` arguments, the first of
        // them the service's name, which lives through this call.
        let handle = unsafe { RegisterServiceCtrlHandlerExW(*arguments, Some(told), ptr::null()) };
        if handle.is_null() {
            return;
        }
        STATUS_TO.store(handle, Ordering::SeqCst);
        say(SERVICE_RUNNING);
        let (told, wake) = &TOLD_TO_STOP;
        let mut stop = told.lock().expect("no holder of the lock panics");
        while !*stop {
            stop = wake.wait(stop).expect("no holder of the lock panics");
        }
        say(SERVICE_STOPPED);
    }

    /// Hand this process to the service manager, until the service has
    /// stopped. An error is Windows's own, as where no service manager
    /// started the program.
    pub fn serve() -> Result<(), u32> {
        // A service in a process of its own is found whatever name the
        // table gives it.
        let mut no_name = [0u16];
        let table = [
            SERVICE_TABLE_ENTRYW {
                lpServiceName: no_name.as_mut_ptr(),
                lpServiceProc: Some(run),
            },
            SERVICE_TABLE_ENTRYW {
                lpServiceName: ptr::null_mut(),
                lpServiceProc: None,
            },
        ];
        // SAFETY: the table ends in an entry of nothing, and lives
        // through the call, which returns once the service has stopped.
        match unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
            // SAFETY: the call reads this thread's last error alone.
            0 => Err(unsafe { GetLastError() }),
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
fn main() {
    if let Err(status) = service::serve() {
        eprintln!(
            "lusid-test-service runs as a Windows service alone: the service manager did not take it (Windows's error {status})"
        );
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("lusid-test-service is a Windows service, and is built for Windows alone");
    std::process::exit(1);
}
