//! Cross-platform RAII guard for child process trees.
//!
//! On Windows, `ProcessJobGuard` wraps a Win32 Job Object configured with
//! `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Any child process assigned to the job
//! (and all descendants it spawns afterwards) is automatically terminated by the
//! Windows kernel when the guard is dropped, even if this process crashes.

#[cfg(windows)]
mod platform {
    use std::io;
    use std::mem::{self, size_of};
    use std::ptr;

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
    };

    /// RAII wrapper around an owned Win32 Job Object handle.
    pub struct ProcessJobGuard {
        handle: HANDLE,
    }

    // SAFETY: A Win32 Job Object handle is an opaque kernel object reference owned
    // exclusively by this guard. Kernel calls (`AssignProcessToJobObject`,
    // `TerminateJobObject`, `CloseHandle`) are thread-safe, and `Drop` runs once
    // with `&mut self`.
    unsafe impl Send for ProcessJobGuard {}
    // SAFETY: Shared references only invoke thread-safe Win32 kernel APIs on the
    // immutable `HANDLE`; destruction requires exclusive ownership (`Drop`).
    unsafe impl Sync for ProcessJobGuard {}

    impl ProcessJobGuard {
        /// Creates a new Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`.
        pub fn new() -> io::Result<Self> {
            // SAFETY: Both arguments are nullable pointers requesting default security
            // attributes and an unnamed job object.
            let handle = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
            if handle.is_null() || handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            // SAFETY: `JOBOBJECT_EXTENDED_LIMIT_INFORMATION` is a plain-old-data C struct
            // where all-zero bytes represent a valid initialized value.
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;

            let info_len = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
                .map_err(|_| {
                    io::Error::new(io::ErrorKind::InvalidInput, "job info size overflow")
                })?;

            // SAFETY: `handle` is a valid newly-created Job Object handle, `info` is a
            // properly aligned and fully initialized `JOBOBJECT_EXTENDED_LIMIT_INFORMATION`
            // struct living for the duration of the call, and `info_len` matches its exact
            // byte size as required by `JobObjectExtendedLimitInformation`.
            let ok = unsafe {
                SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    info_len,
                )
            };

            if ok == 0 {
                let err = io::Error::last_os_error();
                // SAFETY: `handle` was returned by `CreateJobObjectW` and is owned solely
                // by this function on the error path; closing it prevents a handle leak.
                let closed = unsafe { CloseHandle(handle) };
                debug_assert_ne!(closed, 0);
                return Err(err);
            }

            Ok(Self { handle })
        }

        /// Assigns an existing process ID to this Job Object.
        ///
        /// Note: only descendants spawned *after* assignment inherit job membership.
        pub fn assign_pid(&self, pid: u32) -> io::Result<()> {
            if pid == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "cannot assign PID 0 to job object",
                ));
            }
            if self.handle.is_null() || self.handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "job object handle is closed",
                ));
            }

            // SAFETY: `OpenProcess` takes plain integer access flags, a boolean inherit
            // flag (`0` = FALSE), and a process ID. It returns a new handle or NULL.
            let proc_handle = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
            if proc_handle.is_null() || proc_handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::last_os_error());
            }

            // SAFETY: `self.handle` is a valid Job Object handle owned by `self`, and
            // `proc_handle` is a valid process handle opened with `PROCESS_SET_QUOTA |
            // PROCESS_TERMINATE` just above.
            let assign_ok = unsafe { AssignProcessToJobObject(self.handle, proc_handle) };
            let assign_err = if assign_ok == 0 {
                Some(io::Error::last_os_error())
            } else {
                None
            };

            // SAFETY: `proc_handle` is a temporary handle opened in this function and is
            // not stored anywhere; closing it exactly once releases the kernel handle.
            let closed = unsafe { CloseHandle(proc_handle) };
            debug_assert_ne!(closed, 0);

            match assign_err {
                Some(err) => Err(err),
                None => Ok(()),
            }
        }

        /// Forcefully terminates every process currently associated with this Job Object.
        pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
            if self.handle.is_null() || self.handle == INVALID_HANDLE_VALUE {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "job object handle is closed",
                ));
            }

            // SAFETY: `self.handle` is a valid owned Job Object handle and `exit_code` is
            // a plain scalar status code.
            let ok = unsafe { TerminateJobObject(self.handle, exit_code) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }

    impl Drop for ProcessJobGuard {
        fn drop(&mut self) {
            let handle = mem::replace(&mut self.handle, ptr::null_mut());
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                // SAFETY: `handle` is owned exclusively by this guard and was swapped with
                // null so it cannot be double-closed. Because
                // `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` is set, closing the last handle kills
                // all assigned processes and their descendants.
                let closed = unsafe { CloseHandle(handle) };
                if closed == 0 {
                    // Never panic inside Drop.
                    let _err_code = io::Error::last_os_error().raw_os_error();
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    use std::io;

    /// No-op cross-platform placeholder for non-Windows hosts.
    #[derive(Debug, Default)]
    pub struct ProcessJobGuard;

    impl ProcessJobGuard {
        pub fn new() -> io::Result<Self> {
            Ok(Self)
        }

        pub fn assign_pid(&self, _pid: u32) -> io::Result<()> {
            Ok(())
        }

        pub fn terminate(&self, _exit_code: u32) -> io::Result<()> {
            Ok(())
        }
    }
}

pub use platform::ProcessJobGuard;

#[cfg(all(test, windows))]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    use super::ProcessJobGuard;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const STILL_ACTIVE: u32 = 259;

    fn is_process_alive(pid: u32) -> bool {
        // SAFETY: `OpenProcess` takes plain scalar flags and a PID.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() || handle == INVALID_HANDLE_VALUE {
            return false;
        }
        let mut exit_code: u32 = 0;
        // SAFETY: `handle` is valid and `exit_code` points to initialized writable stack memory.
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
        // SAFETY: `handle` is closed exactly once before returning.
        unsafe { CloseHandle(handle) };
        ok != 0 && exit_code == STILL_ACTIVE
    }

    fn spawn_parent_with_grandchild(
        job: &ProcessJobGuard,
    ) -> Result<(std::process::Child, u32), Box<dyn std::error::Error>> {
        let script = concat!(
            "[void][Console]::In.ReadLine(); ",
            "$p = Start-Process -FilePath 'ping.exe' -ArgumentList '-n','30','127.0.0.1' -WindowStyle Hidden -PassThru; ",
            "[Console]::Out.WriteLine($p.Id); ",
            "[Console]::Out.Flush(); ",
            "Start-Sleep -Seconds 30"
        );

        let mut child = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;

        job.assign_pid(child.id())?;

        let mut stdin = child.stdin.take().ok_or("missing child stdin")?;
        stdin.write_all(b"go\n")?;
        stdin.flush()?;
        drop(stdin);

        let stdout = child.stdout.take().ok_or("missing child stdout")?;
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let grandchild_pid: u32 = line.trim().parse()?;

        Ok((child, grandchild_pid))
    }

    fn wait_for_both_dead(child: &mut std::process::Child, grandchild_pid: u32, timeout: Duration) {
        let start = Instant::now();
        let child_pid = child.id();
        while start.elapsed() < timeout {
            let _ = child.try_wait();
            if !is_process_alive(child_pid) && !is_process_alive(grandchild_pid) {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!(
            "process tree still alive after {:?}: child({child_pid})={}, grandchild({grandchild_pid})={}",
            timeout,
            is_process_alive(child_pid),
            is_process_alive(grandchild_pid)
        );
    }

    #[test]
    fn drop_kills_child_and_grandchild_within_one_second() {
        let job = ProcessJobGuard::new().expect("create job object");
        let (mut child, grandchild_pid) =
            spawn_parent_with_grandchild(&job).expect("spawn parent and grandchild");

        assert!(
            is_process_alive(child.id()),
            "child must be alive before drop"
        );
        assert!(
            is_process_alive(grandchild_pid),
            "grandchild must be alive before drop"
        );

        let t0 = Instant::now();
        drop(job);
        wait_for_both_dead(&mut child, grandchild_pid, Duration::from_secs(1));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn terminate_kills_child_and_grandchild_within_one_second() {
        let job = ProcessJobGuard::new().expect("create job object");
        let (mut child, grandchild_pid) =
            spawn_parent_with_grandchild(&job).expect("spawn parent and grandchild");

        assert!(
            is_process_alive(child.id()),
            "child must be alive before terminate"
        );
        assert!(
            is_process_alive(grandchild_pid),
            "grandchild must be alive before terminate"
        );

        let t0 = Instant::now();
        job.terminate(42).expect("terminate job object");
        wait_for_both_dead(&mut child, grandchild_pid, Duration::from_secs(1));
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn assign_pid_rejects_zero() {
        let job = ProcessJobGuard::new().expect("create job object");
        let err = job.assign_pid(0).expect_err("pid 0 must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
