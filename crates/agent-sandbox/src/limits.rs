//! The caps on a run: memory, process count and CPU share for the whole tree (a cgroup on Linux, a job object on
//! Windows), and the output kept. The wall clock is enforced by each backend. A cap that cannot be set refuses the run.
//!
//! `cpu_percent` is a percentage of one core: 200 means two cores' worth.

use mm_agent_core::traits::{Limits, SandboxError};

/// What is kept of each of a run's output streams: the end, where a harness reports how it ended.
pub const OUTPUT_CAP: usize = 8 * 1024 * 1024;

pub(crate) fn check(limits: &Limits) -> Result<(), SandboxError> {
    if limits.memory_bytes == 0 || limits.max_processes == 0 || limits.cpu_percent == 0 || limits.wall_secs == 0 {
        return Err(crate::unavailable("a limit is zero; every run is capped"));
    }
    Ok(())
}

/// The last `OUTPUT_CAP` bytes of a stream.
#[derive(Default)]
pub(crate) struct Tail(Vec<u8>);

impl Tail {
    pub fn push(&mut self, data: &[u8]) {
        self.0.extend_from_slice(data);
        if self.0.len() > 2 * OUTPUT_CAP {
            self.0.drain(..self.0.len() - OUTPUT_CAP);
        }
    }

    pub fn text(mut self) -> String {
        if self.0.len() > OUTPUT_CAP {
            self.0.drain(..self.0.len() - OUTPUT_CAP);
        }
        String::from_utf8_lossy(&self.0).into_owned()
    }
}

/// `cpu.max` of a cgroup: quota and period in microseconds.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn cpu_max(percent: u32) -> String {
    format!("{} 100000", u64::from(percent) * 1000)
}

/// A job object's hard cap, in hundredths of a percent of all `cpus` together.
#[cfg_attr(not(windows), allow(dead_code))]
fn job_cpu_rate(percent: u32, cpus: usize) -> u32 {
    (u64::from(percent) * 100 / cpus.max(1) as u64).clamp(1, 10_000) as u32
}

#[cfg(target_os = "linux")]
pub(crate) use cgroup::Cgroup;
#[cfg(windows)]
pub(crate) use job::Job;

#[cfg(target_os = "linux")]
mod cgroup {
    use std::fs;
    use std::io::Write;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use super::*;

    /// The cgroup of one run. Dropping it kills everything inside and removes it.
    pub(crate) struct Cgroup(PathBuf);

    /// The cgroup this process is in.
    fn own() -> Result<PathBuf, SandboxError> {
        let text = fs::read_to_string("/proc/self/cgroup").map_err(crate::unavailable)?;
        let path = text
            .lines()
            .find_map(|l| l.strip_prefix("0::/"))
            .ok_or_else(|| crate::unavailable("no cgroup v2 here"))?;
        Ok(Path::new("/sys/fs/cgroup").join(path))
    }

    impl Cgroup {
        /// A child of `parent` (default: this process's own cgroup), which must be delegated to this user with the
        /// memory, pids and cpu controllers enabled for its children.
        pub fn create(parent: Option<&Path>, limits: &Limits) -> Result<Self, SandboxError> {
            let parent = match parent {
                Some(p) => p.to_path_buf(),
                None => own()?,
            };
            let dir = parent.join(format!("mm-agent-{}", uuid::Uuid::new_v4().simple()));
            fs::create_dir(&dir).map_err(|e| crate::unavailable(format!("no cgroup limits: {e}")))?;
            let cgroup = Self(dir);
            // Not created when missing: a controller that is not enabled has no file.
            let set = |file: &str, value: String| {
                fs::OpenOptions::new()
                    .write(true)
                    .open(cgroup.0.join(file))
                    .and_then(|mut f| f.write_all(value.as_bytes()))
                    .map_err(|e| crate::unavailable(format!("no cgroup limit {file}: {e}")))
            };
            set("memory.max", limits.memory_bytes.to_string())?;
            // Absent when the kernel does not account swap.
            if cgroup.0.join("memory.swap.max").exists() {
                set("memory.swap.max", "0".into())?;
            }
            set("memory.oom.group", "1".into())?;
            set("pids.max", limits.max_processes.to_string())?;
            set("cpu.max", cpu_max(limits.cpu_percent))?;
            if !cgroup.0.join("cgroup.kill").exists() {
                return Err(crate::unavailable("the kernel cannot kill a cgroup"));
            }
            Ok(cgroup)
        }

        /// Writing `0` to this file moves the writer in.
        pub fn procs(&self) -> Result<fs::File, SandboxError> {
            fs::OpenOptions::new()
                .write(true)
                .open(self.0.join("cgroup.procs"))
                .map_err(crate::unavailable)
        }

        pub fn kill(&self) {
            if let Err(e) = fs::write(self.0.join("cgroup.kill"), "1") {
                tracing::warn!("cannot kill a sandbox cgroup: {e}");
            }
        }
    }

    impl Drop for Cgroup {
        fn drop(&mut self) {
            self.kill();
            // The killed processes leave a moment later.
            for _ in 0..200 {
                if fs::remove_dir(&self.0).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            tracing::warn!("a sandbox cgroup was left behind");
        }
    }
}

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::JobObjects::*;

    use super::*;

    /// The job object of one run. Dropping the last handle kills everything inside.
    pub(crate) struct Job(OwnedHandle);

    impl Job {
        pub fn create(limits: &Limits) -> Result<Self, SandboxError> {
            let fail = |what: &str| {
                let error = std::io::Error::last_os_error();
                crate::unavailable(format!("no job limits ({what}): {error}"))
            };
            // SAFETY: no attributes and no name; a null result is checked before the handle is owned.
            let raw = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
            if raw.is_null() {
                return Err(fail("create"));
            }
            // SAFETY: a handle this process just created and nothing else owns.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(raw) });
            // SAFETY: a plain C structure for which all zeroes means "no limit".
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_JOB_MEMORY
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            info.BasicLimitInformation.ActiveProcessLimit = limits.max_processes;
            info.JobMemoryLimit = usize::try_from(limits.memory_bytes).unwrap_or(usize::MAX);
            if !job.set(JobObjectExtendedLimitInformation, &info) {
                return Err(fail("memory and processes"));
            }
            // SAFETY: as above.
            let mut cpu: JOBOBJECT_CPU_RATE_CONTROL_INFORMATION = unsafe { std::mem::zeroed() };
            cpu.ControlFlags = JOB_OBJECT_CPU_RATE_CONTROL_ENABLE | JOB_OBJECT_CPU_RATE_CONTROL_HARD_CAP;
            let cpus = std::thread::available_parallelism().map_or(1, |n| n.get());
            cpu.Anonymous.CpuRate = job_cpu_rate(limits.cpu_percent, cpus);
            if !job.set(JobObjectCpuRateControlInformation, &cpu) {
                return Err(fail("cpu"));
            }
            Ok(job)
        }

        fn set<T>(&self, class: JOBOBJECTINFOCLASS, info: &T) -> bool {
            // SAFETY: `info` is the structure `class` names, passed with its own size.
            unsafe {
                SetInformationJobObject(
                    self.handle(),
                    class,
                    (info as *const T).cast(),
                    std::mem::size_of::<T>() as u32,
                ) != 0
            }
        }

        pub fn handle(&self) -> HANDLE {
            self.0.as_raw_handle()
        }

        pub fn kill(&self) {
            // SAFETY: the handle lives as long as `self`.
            unsafe { TerminateJobObject(self.handle(), 1) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_shares_are_percentages_of_one_core() {
        assert_eq!(cpu_max(50), "50000 100000");
        assert_eq!(cpu_max(200), "200000 100000");
        assert_eq!(job_cpu_rate(100, 8), 1250);
        assert_eq!(job_cpu_rate(1600, 8), 10_000);
        assert_eq!(job_cpu_rate(1, 256), 1);
    }

    #[test]
    fn a_zero_limit_is_refused() {
        let all = Limits {
            memory_bytes: 1,
            max_processes: 1,
            cpu_percent: 1,
            wall_secs: 1,
        };
        assert!(check(&all).is_ok());
        for zeroed in [
            Limits { memory_bytes: 0, ..all },
            Limits {
                max_processes: 0,
                ..all
            },
            Limits { cpu_percent: 0, ..all },
            Limits { wall_secs: 0, ..all },
        ] {
            assert!(matches!(check(&zeroed), Err(SandboxError::Unavailable(_))));
        }
    }

    #[test]
    fn the_end_of_a_long_output_is_kept() {
        let mut tail = Tail::default();
        for _ in 0..3 {
            tail.push(&vec![b'a'; OUTPUT_CAP]);
        }
        tail.push(b"end");
        let text = tail.text();
        assert_eq!(text.len(), OUTPUT_CAP);
        assert!(text.ends_with("aend"));
    }
}
