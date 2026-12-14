//! The `appcontainer` backend (design 4.5): Windows, for commands that need no network. Each run gets a container of
//! its own with no capabilities, access to its three folders only, and a job object with the limits. A port of ABP's
//! `appcontainer.py`, with a container per run instead of a shared one, and no grant on parent folders.
//!
//! `argv[0]` must be an absolute path: nothing is searched for. `cmd.exe` inside a container cannot start a program in
//! the foreground ("Access is denied"; a pipe or `start /b /wait` works), so name the program itself in `argv`.

use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use mm_agent_core::traits::{Network, ProbeReport, Sandbox, SandboxError, SandboxExit, SandboxSpec};

use crate::{check_spec, probe, unavailable};

#[derive(Default)]
pub struct AppContainerSandbox {
    proven: AtomicBool,
}

impl AppContainerSandbox {
    pub fn new() -> Self {
        Self::default()
    }

    async fn launch(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        let folders = check_spec(spec)?;
        if spec.network != Network::None {
            return Err(unavailable("an AppContainer has no network; this run needs one"));
        }
        #[cfg(windows)]
        {
            win::launch(spec.clone(), folders).await
        }
        #[cfg(not(windows))]
        {
            let _ = (folders.workspace, folders.scratch, folders.output);
            Err(unavailable("AppContainers exist only on Windows"))
        }
    }
}

#[async_trait]
impl Sandbox for AppContainerSandbox {
    fn backend(&self) -> &str {
        "appcontainer"
    }

    async fn probe(&self) -> ProbeReport {
        probe::probe(|spec| async move { self.launch(&spec).await }).await
    }

    async fn run(&self, spec: &SandboxSpec) -> Result<SandboxExit, SandboxError> {
        if !self.proven.load(Ordering::Acquire) {
            let report = self.probe().await;
            if !report.passed() {
                return Err(unavailable(format!("the probes failed: {}", report.detail)));
            }
            self.proven.store(true, Ordering::Release);
        }
        self.launch(spec).await
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::{c_void, OsStr};
    use std::fs::File;
    use std::io::Read;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::ptr::{null, null_mut};
    use std::sync::{Arc, Mutex};

    use windows_sys::Win32::Foundation::*;
    use windows_sys::Win32::Security::Authorization::*;
    use windows_sys::Win32::Security::Isolation::*;
    use windows_sys::Win32::Security::*;
    use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::*;

    use super::*;
    use crate::limits::{Job, Tail};
    use crate::Folders;

    /// Read, write, run and delete.
    const MODIFY: u32 = 0x1301BF;

    fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain([0]).collect()
    }

    fn last(what: &str) -> SandboxError {
        let error = std::io::Error::last_os_error();
        unavailable(format!("{what}: {error}"))
    }

    /// The container of one run and the grants made to it. Dropping it takes both back.
    struct Container {
        name: Vec<u16>,
        sid: PSID,
        granted: Vec<PathBuf>,
    }

    // SAFETY: the SID is an allocation this value alone owns and frees; nothing mutates it.
    unsafe impl Send for Container {}
    // SAFETY: as above.
    unsafe impl Sync for Container {}

    impl Container {
        fn create() -> Result<Self, SandboxError> {
            let name = wide(format!("mm.agent.{}", uuid::Uuid::new_v4().simple()));
            let text = wide("ModelMistress agent sandbox");
            let mut sid: PSID = null_mut();
            // SAFETY: terminated strings, no capabilities, and a place for the SID.
            let hr =
                unsafe { CreateAppContainerProfile(name.as_ptr(), text.as_ptr(), text.as_ptr(), null(), 0, &mut sid) };
            if hr != 0 {
                return Err(unavailable(format!("no AppContainer profile (0x{:08X})", hr as u32)));
            }
            Ok(Self {
                name,
                sid,
                granted: Vec::new(),
            })
        }

        /// Adds or takes back the container's access to `folder` and everything in it.
        fn access(&self, folder: &Path, mode: ACCESS_MODE) -> Result<(), SandboxError> {
            let path = wide(folder);
            let fail = |what: &str, code: u32| {
                let error = std::io::Error::from_raw_os_error(code as i32);
                unavailable(format!("{what} the permissions of {}: {error}", folder.display()))
            };
            let (mut dacl, mut descriptor, mut new_dacl) = (null_mut(), null_mut(), null_mut());
            // SAFETY: a terminated path and places for the results; `descriptor` owns `dacl`, and both allocations
            // are freed here.
            unsafe {
                let code = GetNamedSecurityInfoW(
                    path.as_ptr(),
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    &mut dacl,
                    null_mut(),
                    &mut descriptor,
                );
                if code != 0 {
                    return Err(fail("cannot read", code));
                }
                let entry = EXPLICIT_ACCESS_W {
                    grfAccessPermissions: MODIFY,
                    grfAccessMode: mode,
                    grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
                    Trustee: TRUSTEE_W {
                        pMultipleTrustee: null_mut(),
                        MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                        TrusteeForm: TRUSTEE_IS_SID,
                        TrusteeType: TRUSTEE_IS_UNKNOWN,
                        ptstrName: self.sid.cast(),
                    },
                };
                let mut code = SetEntriesInAclW(1, &entry, dacl, &mut new_dacl);
                if code == 0 {
                    code = SetNamedSecurityInfoW(
                        path.as_ptr(),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        null_mut(),
                        null_mut(),
                        new_dacl,
                        null(),
                    );
                    LocalFree(new_dacl.cast());
                }
                LocalFree(descriptor);
                if code != 0 {
                    return Err(fail("cannot change", code));
                }
            }
            Ok(())
        }

        fn grant(&mut self, folder: &Path) -> Result<(), SandboxError> {
            // Listed first, so a grant that fails half way is taken back too.
            self.granted.push(folder.to_path_buf());
            self.access(folder, GRANT_ACCESS)
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            for folder in &self.granted {
                if let Err(e) = self.access(folder, REVOKE_ACCESS) {
                    tracing::warn!("{e}");
                }
            }
            // SAFETY: the profile and SID this value made.
            unsafe {
                DeleteAppContainerProfile(self.name.as_ptr());
                FreeSid(self.sid);
            }
        }
    }

    fn inherit(handle: &impl AsRawHandle) -> Result<(), SandboxError> {
        // SAFETY: a live handle.
        let ok = unsafe { SetHandleInformation(handle.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
        (ok != 0).then_some(()).ok_or_else(|| last("no inheritable handle"))
    }

    /// A pipe: this process's end, and the inheritable end of the program.
    fn pipe(program_reads: bool) -> Result<(OwnedHandle, OwnedHandle), SandboxError> {
        let (mut read, mut write) = (null_mut(), null_mut());
        // SAFETY: places for two handles.
        if unsafe { CreatePipe(&mut read, &mut write, null(), 0) } == 0 {
            return Err(last("no pipe"));
        }
        // SAFETY: two handles just created, owned from here on.
        let (read, write) = unsafe { (OwnedHandle::from_raw_handle(read), OwnedHandle::from_raw_handle(write)) };
        let (ours, theirs) = if program_reads { (write, read) } else { (read, write) };
        inherit(&theirs)?;
        Ok((ours, theirs))
    }

    /// Quoting as the C runtime splits a command line.
    fn quote(arg: &str) -> String {
        if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '"']) {
            return arg.to_string();
        }
        let mut out = String::from("\"");
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    out.extend(std::iter::repeat_n('\\', slashes + 1));
                    slashes = 0;
                }
                _ => slashes = 0,
            }
            out.push(c);
        }
        out.extend(std::iter::repeat_n('\\', slashes));
        out.push('"');
        out
    }

    /// `cmd.exe` reads its command line its own way: what follows `/c` is passed as written, inside one pair of quotes
    /// that `/s` removes.
    fn command_line(argv: &[String]) -> String {
        let cmd = Path::new(&argv[0])
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("cmd.exe"));
        match argv.iter().position(|a| a.eq_ignore_ascii_case("/c")) {
            Some(at) if cmd && at > 0 => {
                let head: Vec<String> = argv[..at].iter().map(|a| quote(a)).collect();
                format!("{} /s /c \"{}\"", head.join(" "), argv[at + 1..].join(" "))
            }
            _ => argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" "),
        }
    }

    /// The spec's environment. Windows does not start a program in a container without `LOCALAPPDATA` (which it
    /// then points at the container's own folder), so that one is added, as the scratch folder, when absent.
    fn environment(spec: &SandboxSpec, scratch: &Path) -> Vec<u16> {
        let mut block: Vec<u16> = spec
            .env
            .iter()
            .flat_map(|(name, value)| wide(format!("{name}={value}")))
            .collect();
        if !spec.env.keys().any(|k| k.eq_ignore_ascii_case("LOCALAPPDATA")) {
            block.extend(wide(format!("LOCALAPPDATA={}", scratch.display())));
        }
        block.push(0);
        block
    }

    /// Held while inheritable handles exist, so two runs cannot inherit each other's pipes.
    static SPAWN: Mutex<()> = Mutex::new(());

    /// Starts the program suspended in the container, with only the three given handles.
    fn create_process(
        spec: &SandboxSpec,
        folders: &Folders,
        sid: PSID,
        mut handles: [HANDLE; 3],
    ) -> Result<(OwnedHandle, OwnedHandle), SandboxError> {
        let application = wide(&spec.argv[0]);
        let mut line = wide(command_line(&spec.argv));
        let directory = wide(&folders.workspace);
        let environment = environment(spec, &folders.scratch);
        let mut capabilities = SECURITY_CAPABILITIES {
            AppContainerSid: sid,
            Capabilities: null_mut(),
            CapabilityCount: 0,
            Reserved: 0,
        };
        let mut size = 0;
        // SAFETY: asks for the size only.
        unsafe { InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size) };
        // Of u64 for alignment.
        let mut list = vec![0u64; size.div_ceil(8)];
        let attributes = list.as_mut_ptr().cast::<c_void>();
        // SAFETY: `attributes` is as large as asked; everything the list and the call point to outlives both, and the
        // list is deleted before this block ends.
        unsafe {
            if InitializeProcThreadAttributeList(attributes, 2, 0, &mut size) == 0 {
                return Err(last("no attribute list"));
            }
            let set = |attribute: u32, value: *const c_void, bytes: usize| {
                UpdateProcThreadAttribute(attributes, 0, attribute as usize, value, bytes, null_mut(), null()) != 0
            };
            let confined = set(
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
                (&mut capabilities as *mut SECURITY_CAPABILITIES).cast(),
                std::mem::size_of::<SECURITY_CAPABILITIES>(),
            ) && set(
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
                handles.as_mut_ptr().cast(),
                std::mem::size_of_val(&handles),
            );
            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = handles[0];
            startup.StartupInfo.hStdOutput = handles[1];
            startup.StartupInfo.hStdError = handles[2];
            startup.lpAttributeList = attributes;
            let mut info: PROCESS_INFORMATION = std::mem::zeroed();
            let started = confined
                && CreateProcessW(
                    application.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT | CREATE_SUSPENDED | CREATE_NO_WINDOW,
                    environment.as_ptr().cast(),
                    directory.as_ptr(),
                    &startup.StartupInfo,
                    &mut info,
                ) != 0;
            let error = (!started).then(|| last("cannot start the program in the AppContainer"));
            DeleteProcThreadAttributeList(attributes);
            match error {
                Some(error) => Err(error),
                None => Ok((
                    OwnedHandle::from_raw_handle(info.hProcess),
                    OwnedHandle::from_raw_handle(info.hThread),
                )),
            }
        }
    }

    /// A started run. Dropping it kills the tree, then takes the grants back.
    struct Running {
        job: Job,
        process: OwnedHandle,
        _container: Container,
    }

    impl Drop for Running {
        fn drop(&mut self) {
            self.job.kill();
        }
    }

    type Streams = (OwnedHandle, OwnedHandle);

    fn start(spec: &SandboxSpec, folders: Folders) -> Result<(Running, Streams), SandboxError> {
        if !Path::new(&spec.argv[0]).is_absolute() {
            return Err(SandboxError::Failed(format!(
                "not an absolute program: {}",
                spec.argv[0]
            )));
        }
        let job = Job::create(&spec.limits)?;
        let mut container = Container::create()?;
        for folder in [&folders.workspace, &folders.scratch, &folders.output] {
            container.grant(folder)?;
        }

        let spawning = SPAWN.lock().unwrap_or_else(|e| e.into_inner());
        let stdin: OwnedHandle = match &spec.stdin {
            Some(path) => {
                let file = File::open(path).map_err(|e| SandboxError::Failed(format!("stdin: {e}")))?;
                inherit(&file)?;
                file.into()
            }
            // This process's end is closed at once: the program reads end of file.
            None => pipe(true)?.1,
        };
        let (stdout, their_stdout) = pipe(false)?;
        let (stderr, their_stderr) = pipe(false)?;
        let handles = [
            stdin.as_raw_handle(),
            their_stdout.as_raw_handle(),
            their_stderr.as_raw_handle(),
        ];
        let (process, thread) = create_process(spec, &folders, container.sid, handles)?;
        drop((stdin, their_stdout, their_stderr));
        drop(spawning);

        // Into the job while suspended, so nothing it starts can be outside.
        // SAFETY: live handles.
        unsafe {
            if AssignProcessToJobObject(job.handle(), process.as_raw_handle()) == 0 {
                let error = last("cannot put the program in its job");
                TerminateProcess(process.as_raw_handle(), 1);
                return Err(error);
            }
            if ResumeThread(thread.as_raw_handle()) == u32::MAX {
                let error = last("cannot resume the program");
                TerminateProcess(process.as_raw_handle(), 1);
                return Err(error);
            }
        }
        let running = Running {
            job,
            process,
            _container: container,
        };
        Ok((running, (stdout, stderr)))
    }

    fn collect(handle: OwnedHandle) -> String {
        let mut tail = Tail::default();
        let mut pipe = File::from(handle);
        let mut buffer = vec![0; 64 * 1024];
        while let Ok(n @ 1..) = pipe.read(&mut buffer) {
            tail.push(&buffer[..n]);
        }
        tail.text()
    }

    /// Kills the tree of a run when the future waiting for it is dropped.
    struct KillOnDrop(Arc<Running>);

    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            self.0.job.kill();
        }
    }

    pub(super) async fn launch(spec: SandboxSpec, folders: Folders) -> Result<SandboxExit, SandboxError> {
        let failed = |e: tokio::task::JoinError| SandboxError::Failed(e.to_string());
        let millis = spec.limits.wall_secs.saturating_mul(1000).min(u64::from(INFINITE - 1)) as u32;
        let (running, (stdout, stderr)) = tokio::task::spawn_blocking(move || start(&spec, folders))
            .await
            .map_err(failed)??;
        let stdout = tokio::task::spawn_blocking(move || collect(stdout));
        let stderr = tokio::task::spawn_blocking(move || collect(stderr));
        let running = Arc::new(running);
        let guard = KillOnDrop(running.clone());
        let waiting = running;
        let (timed_out, code) = tokio::task::spawn_blocking(move || {
            let process = waiting.process.as_raw_handle();
            let mut code = 0;
            // SAFETY: the process handle lives as long as `waiting`.
            unsafe {
                let wait = WaitForSingleObject(process, millis);
                if wait != WAIT_OBJECT_0 {
                    waiting.job.kill();
                    WaitForSingleObject(process, INFINITE);
                }
                let known = GetExitCodeProcess(process, &mut code) != 0;
                (wait == WAIT_TIMEOUT, known.then_some(code as i32))
            }
        })
        .await
        .map_err(failed)?;
        // Whatever it left running goes, which also ends the output streams; then the grants are taken back.
        drop(guard);
        Ok(SandboxExit {
            exit_code: if timed_out { None } else { code },
            timed_out,
            stdout: stdout.await.map_err(failed)?,
            stderr: stderr.await.map_err(failed)?,
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn command_lines() {
            assert_eq!(quote("plain"), "plain");
            assert_eq!(quote(r#"a "b" c\"#), r#""a \"b\" c\\""#);
            let argv = [r"C:\W\cmd.exe", "/d", "/c", r#"type "a b""#].map(String::from);
            assert_eq!(command_line(&argv), r#"C:\W\cmd.exe /d /s /c "type "a b"""#);
            let argv = ["x.exe", "/c", "a b"].map(String::from);
            assert_eq!(command_line(&argv), r#"x.exe /c "a b""#);
        }
    }
}
