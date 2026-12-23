//! The job this `lusid` is in, on Windows, and how it starts the worker of
//! a run there.
//!
//! A job holds processes, and whoever made it can have the system end
//! every one of them together, as when the job's last handle is closed. A
//! process started by one in a job joins that job. OpenSSH for Windows
//! puts what a session starts in such a job, which ends its processes once
//! the session's first process has ended. So the worker `lusid` starts in
//! a session would end with it, and the run with the worker.
//!
//! A run is its worker's own, so `lusid` starts that worker outside the
//! job, where the job lets a process leave. Only a start takes a process
//! out: one that is in a job never leaves it. So this is `lusid`'s to do,
//! where the console is the worker's own to leave (`own_session` in
//! `lusid-apply/src/session.rs`). A job that lets no process leave keeps
//! the worker, and `lusid` says so: the run then ends where that job ends
//! its processes, which is its maker's to say.
//!
//! Read on Windows 11 26H2 with OpenSSH for Windows 9.5 on 2026-12-23:
//!
//! - A session's shell was in a job whose flags read `0x2800`, with a
//!   terminal and with none: it ends its processes as it closes, and lets
//!   one leave.
//! - A program started there with no flag was gone once the session's
//!   command had ended. One started with `CREATE_BREAKAWAY_FROM_JOB`
//!   lived on.
//! - That program was still in a job, by `IsProcessInJob`: one lies
//!   around the session's own, and ended nothing as the session closed.
//!   So whether a process is in any job says nothing of what ends it, and
//!   the worker does not ask.
//! - In a job that lets no process leave, a start with that flag was
//!   refused with the system's error 5.

/// The flag of a job's limits that lets a process leave the job where its
/// start asks to: `JOB_OBJECT_LIMIT_BREAKAWAY_OK` (Microsoft's
/// "JOBOBJECT_BASIC_LIMIT_INFORMATION structure").
const LETS_A_START_LEAVE: u32 = 0x0800;

/// The flag of a job's limits by which no process started in the job joins
/// it: `JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK`, from the same page.
const TAKES_NO_START: u32 = 0x1000;

/// How `lusid` starts the worker of a run, by the job `lusid` is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Start {
    /// As any command: `lusid` is in no job, or in one that takes no
    /// process a start makes.
    AsAnyCommand,

    /// Outside the job, which lets a start ask for that.
    OutOfTheJob,

    /// In the job, which lets no process leave it.
    InTheJob,
}

/// How the worker of a run is started by a process in the job whose
/// limits hold `flags`, the nearest one where jobs lie one in another, or
/// in no job where `flags` is `None`.
pub(crate) fn start_in(flags: Option<u32>) -> Start {
    match flags {
        None => Start::AsAnyCommand,
        // Asked first, so that a start leaves each job around this one
        // that lets it, too.
        Some(flags) if flags & LETS_A_START_LEAVE != 0 => Start::OutOfTheJob,
        // Not read on a machine: Microsoft's page says a process such a
        // job's own start makes is "not associated with the job".
        Some(flags) if flags & TAKES_NO_START != 0 => Start::AsAnyCommand,
        Some(_) => Start::InTheJob,
    }
}

/// What `lusid` says where the job it is in keeps the worker of a run.
#[cfg(windows)]
pub(crate) const KEPT_IN_THE_JOB: &str = "lusid is in a job that lets no process leave it, so the run's worker is started in that job: the run goes on past this lusid, and ends where the job ends its processes";

/// The limit flags of the job this process is in, the nearest one, or
/// `None` for a process in no job.
#[cfg(windows)]
pub(crate) fn read() -> std::io::Result<Option<u32>> {
    use windows_sys::Win32::System::{
        JobObjects::{
            IsProcessInJob, JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK,
            JOBOBJECT_BASIC_LIMIT_INFORMATION, JobObjectBasicLimitInformation,
            QueryInformationJobObject,
        },
        Threading::GetCurrentProcess,
    };

    const _: () = assert!(LETS_A_START_LEAVE == JOB_OBJECT_LIMIT_BREAKAWAY_OK);
    const _: () = assert!(TAKES_NO_START == JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK);

    let mut in_a_job = 0;
    // SAFETY: the process's own handle is always open, a null job asks
    // of any job, and `in_a_job` lives through the call, which writes it.
    let asked = unsafe { IsProcessInJob(GetCurrentProcess(), std::ptr::null_mut(), &mut in_a_job) };
    if asked == 0 {
        return Err(std::io::Error::last_os_error());
    }
    if in_a_job == 0 {
        return Ok(None);
    }
    let mut limits = JOBOBJECT_BASIC_LIMIT_INFORMATION::default();
    let size = u32::try_from(size_of::<JOBOBJECT_BASIC_LIMIT_INFORMATION>())
        .expect("a job's limits are a few words");
    // SAFETY: a null job is the one this process is in, `limits` is of the
    // type the class names and of the size given, and lives through the
    // call. No length is asked back.
    let read = unsafe {
        QueryInformationJobObject(
            std::ptr::null_mut(),
            JobObjectBasicLimitInformation,
            (&raw mut limits).cast(),
            size,
            std::ptr::null_mut(),
        )
    };
    if read == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(Some(limits.LimitFlags))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_s_worker_is_started_out_of_a_job_that_lets_it_leave_and_in_one_that_does_not_and_as_any_command_in_none()
     {
        assert_eq!(start_in(None), Start::AsAnyCommand);
        // A session of OpenSSH for Windows 9.5, as the desk read it: its
        // processes end as it closes, and a start may leave it.
        assert_eq!(start_in(Some(0x2800)), Start::OutOfTheJob);
        // A job that bounds a command, as read on a Windows machine
        // whose every command runs under one: it ends its processes as it
        // closes and holds them to a priority, and lets none leave.
        assert_eq!(start_in(Some(0x2020)), Start::InTheJob);
        // A job with no limit at all keeps what is started in it too.
        assert_eq!(start_in(Some(0)), Start::InTheJob);
        // A job that takes no start: nothing to leave.
        assert_eq!(start_in(Some(0x1000)), Start::AsAnyCommand);
        // One that takes none and lets a start leave: the start asks to
        // leave, which a job around it may answer too.
        assert_eq!(start_in(Some(0x1800)), Start::OutOfTheJob);
    }
}
