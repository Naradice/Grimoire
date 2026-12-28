use serde::Serialize;
use std::collections::BTreeMap;
use std::env;
use std::io::{self, Write};
use std::process::{Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const SYNTHETIC_WORKER_ARG: &str = "--synthetic-worker";
const SYNTHETIC_LEAF_ARG: &str = "--synthetic-leaf";
pub(crate) const TERMINATE_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpawnedProcess {
    pub id: String,
    pub child_pid: u32,
    pub grandchild_pid: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CancelledProcess {
    pub id: String,
    pub status: &'static str,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HandleDiagnostics {
    pub handle_count: u32,
    pub active_jobs: usize,
}

pub(crate) fn maybe_run_synthetic_mode() -> Option<ExitCode> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?.into_string().ok()?;
    if args.next().is_some() {
        return None;
    }
    match first.as_str() {
        SYNTHETIC_WORKER_ARG => Some(run_synthetic_worker()),
        SYNTHETIC_LEAF_ARG => Some(run_synthetic_leaf()),
        _ => None,
    }
}

fn run_synthetic_worker() -> ExitCode {
    if has_sensitive_core_env() {
        eprintln!("Synthetic worker refused to run with Core secret environment variables.");
        return ExitCode::FAILURE;
    }
    let Ok(exe) = env::current_exe() else {
        return ExitCode::FAILURE;
    };
    let mut command = Command::new(exe);
    command
        .arg(SYNTHETIC_LEAF_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    strip_core_env(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let Ok(mut leaf) = command.spawn() else {
        return ExitCode::FAILURE;
    };
    let mut stdout = io::stdout().lock();
    if writeln!(stdout, "{} {}", std::process::id(), leaf.id()).is_err() || stdout.flush().is_err() {
        let _ = leaf.kill();
        let _ = leaf.wait();
        return ExitCode::FAILURE;
    }
    drop(stdout);
    let _ = leaf.wait();
    ExitCode::SUCCESS
}

fn run_synthetic_leaf() -> ExitCode {
    if has_sensitive_core_env() {
        return ExitCode::FAILURE;
    }
    loop {
        std::thread::sleep(Duration::from_secs(60));
    }
}

pub(crate) fn has_sensitive_core_env() -> bool {
    env::vars_os().any(|(key, _)| is_core_env_key(&key))
}

pub(crate) fn spawn_synthetic_leaf_grandchild() -> Option<u32> {
    let exe = env::current_exe().ok()?;
    let mut command = Command::new(exe);
    command
        .arg(SYNTHETIC_LEAF_ARG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    strip_core_env(&mut command);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let child = command.spawn().ok()?;
    let pid = child.id();
    // Intentionally leak Child handle; parent's per-run Job Object owns and reaps both parent and grandchild.
    std::mem::forget(child);
    Some(pid)
}

fn is_core_env_key(key: &std::ffi::OsStr) -> bool {
    key.to_string_lossy()
        .to_ascii_uppercase()
        .starts_with("GRIMOIRE_CORE_")
}

fn strip_core_env(command: &mut Command) {
    for (key, _) in env::vars_os() {
        if is_core_env_key(&key) {
            command.env_remove(&key);
        }
    }
}

pub(crate) struct ProcessRegistry {
    inner: Mutex<RegistryState>,
}

struct RegistryState {
    next_id: u64,
    workers: BTreeMap<String, OwnedWorker>,
    run_controls: BTreeMap<String, Arc<OwnedProcessControl>>,
}

impl ProcessRegistry {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(RegistryState {
                next_id: 1,
                workers: BTreeMap::new(),
                run_controls: BTreeMap::new(),
            }),
        }
    }

    pub(crate) fn register_run_process(&self, run_id: &str, control: Arc<OwnedProcessControl>) {
        let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        state.run_controls.insert(run_id.to_owned(), control);
    }

    pub(crate) fn unregister_run_process(&self, run_id: &str) {
        let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        state.run_controls.remove(run_id);
    }

    pub(crate) fn cancel_run_process(&self, run_id: &str) -> bool {
        let control = {
            let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
            state.run_controls.remove(run_id)
        };
        if let Some(control) = control {
            control.terminate_and_reap(TERMINATE_TIMEOUT);
            true
        } else {
            false
        }
    }

    pub(crate) fn spawn_synthetic(&self) -> io::Result<SpawnedProcess> {
        let worker = OwnedWorker::spawn_synthetic()?;
        let child_pid = worker.child_pid;
        let grandchild_pid = worker.grandchild_pid;
        let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
        let id = format!("proc-{}", state.next_id);
        state.next_id += 1;
        state.workers.insert(id.clone(), worker);
        Ok(SpawnedProcess {
            id,
            child_pid,
            grandchild_pid,
        })
    }

    pub(crate) fn cancel(&self, id: &str) -> Option<CancelledProcess> {
        let mut worker = {
            let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
            state.workers.remove(id)?
        };
        worker.terminate_and_reap(TERMINATE_TIMEOUT);
        drop(worker);
        Some(CancelledProcess {
            id: id.to_owned(),
            status: "cancelled",
        })
    }

    pub(crate) fn shutdown_all(&self) {
        let (workers, run_controls): (Vec<OwnedWorker>, Vec<Arc<OwnedProcessControl>>) = {
            let mut state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
            (
                std::mem::take(&mut state.workers).into_values().collect(),
                std::mem::take(&mut state.run_controls).into_values().collect(),
            )
        };
        for mut worker in workers {
            worker.terminate_and_reap(TERMINATE_TIMEOUT);
        }
        for control in run_controls {
            control.terminate_and_reap(TERMINATE_TIMEOUT);
        }
    }

    pub(crate) fn diagnostics(&self) -> io::Result<HandleDiagnostics> {
        let active_jobs = {
            let state = self.inner.lock().unwrap_or_else(|poison| poison.into_inner());
            state.workers.len() + state.run_controls.len()
        };
        Ok(HandleDiagnostics {
            handle_count: current_process_handle_count()?,
            active_jobs,
        })
    }
}

impl Drop for ProcessRegistry {
    fn drop(&mut self) {
        self.shutdown_all();
    }
}

#[cfg(windows)]
mod platform {
    use super::{SYNTHETIC_WORKER_ARG, TERMINATE_TIMEOUT, is_core_env_key};
    use crate::process_descendants::{self, Descendants};
    use std::env;
    use std::ffi::OsStr;
    use std::fs::File;
    use std::io::{self, BufRead, BufReader};
    use std::marker::PhantomData;
    use std::mem::{size_of, zeroed};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, Once, Weak};
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, FILETIME, GetLastError, HANDLE, HANDLE_FLAG_INHERIT,
        INVALID_HANDLE_VALUE, STILL_ACTIVE, SetHandleInformation, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectExtendedLimitInformation,
        JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList, OpenJobObjectW, QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    };
    use windows_sys::Win32::System::Pipes::CreatePipe;
    use windows_sys::Win32::System::Threading::{
        CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
        CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
        GetCurrentProcess, GetExitCodeProcess, GetProcessHandleCount, GetProcessTimes,
        InitializeProcThreadAttributeList, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST,
        PROCESS_INFORMATION,
        ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW, TerminateProcess,
        UpdateProcThreadAttribute, WaitForSingleObject,
    };

    /// Job access rights (winnt.h), which windows-sys leaves out of this feature set.
    const JOB_OBJECT_TERMINATE: u32 = 0x0008;
    const JOB_OBJECT_QUERY: u32 = 0x0004;

    struct OwnedHandle(HANDLE);

    // SAFETY: Win32 kernel handles (Job, Process, Thread, Pipe) are process-wide and safe to move or close across threads.
    unsafe impl Send for OwnedHandle {}
    unsafe impl Sync for OwnedHandle {}

    impl OwnedHandle {
        fn new(raw: HANDLE) -> io::Result<Self> {
            if raw.is_null() || raw == INVALID_HANDLE_VALUE {
                Err(io::Error::last_os_error())
            } else {
                Ok(Self(raw))
            }
        }

        fn raw(&self) -> HANDLE {
            self.0
        }

        fn into_raw(mut self) -> HANDLE {
            let raw = self.0;
            self.0 = null_mut();
            raw
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                unsafe {
                    CloseHandle(self.0);
                }
                self.0 = null_mut();
            }
        }
    }

    struct ProcThreadAttrList<'a> {
        _storage: Vec<usize>,
        ptr: LPPROC_THREAD_ATTRIBUTE_LIST,
        // The list points at these until the process is created.
        _values: PhantomData<&'a [HANDLE]>,
    }

    impl<'a> ProcThreadAttrList<'a> {
        /// The handles the child inherits and the jobs it is a member of from its first
        /// instant. Assigning a job after creation instead would leave a suspended process
        /// behind for good if Core died in between.
        fn new(handles: &'a [HANDLE], jobs: &'a [HANDLE]) -> io::Result<Self> {
            let attributes = [
                (PROC_THREAD_ATTRIBUTE_HANDLE_LIST, handles),
                (PROC_THREAD_ATTRIBUTE_JOB_LIST, jobs),
            ];
            let count = attributes.iter().filter(|(_, values)| !values.is_empty()).count() as u32;
            let mut size = 0usize;
            unsafe {
                InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size);
            }
            if size == 0 {
                return Err(io::Error::last_os_error());
            }
            let word_len = size.div_ceil(size_of::<usize>());
            let mut storage = vec![0usize; word_len];
            let ptr = storage.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST;
            let ok = unsafe { InitializeProcThreadAttributeList(ptr, count, 0, &mut size) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            let list = Self {
                _storage: storage,
                ptr,
                _values: PhantomData,
            };
            for (attribute, values) in attributes {
                if values.is_empty() {
                    continue;
                }
                let updated = unsafe {
                    UpdateProcThreadAttribute(
                        list.ptr,
                        0,
                        attribute as usize,
                        values.as_ptr().cast(),
                        std::mem::size_of_val(values),
                        null_mut(),
                        null_mut(),
                    )
                };
                if updated == 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(list)
        }

        fn as_ptr(&self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
            self.ptr
        }
    }

    impl Drop for ProcThreadAttrList<'_> {
        fn drop(&mut self) {
            unsafe {
                DeleteProcThreadAttributeList(self.ptr);
            }
        }
    }

    struct OwnedJob {
        handle: OwnedHandle,
    }

    impl OwnedJob {
        fn new() -> io::Result<Self> {
            let handle = OwnedHandle::new(unsafe { CreateJobObjectW(null(), null()) })?;
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = unsafe {
                SetInformationJobObject(
                    handle.raw(),
                    JobObjectExtendedLimitInformation,
                    (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                )
            };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(Self { handle })
        }

        /// A job a service lives in: named so Core can find it again, and without
        /// `KILL_ON_JOB_CLOSE`, so it outlives every handle Core holds.
        fn service(name: &str) -> io::Result<Self> {
            let wide = to_wide_null(OsStr::new(name));
            Ok(Self { handle: OwnedHandle::new(unsafe { CreateJobObjectW(null(), wide.as_ptr()) })? })
        }

        fn open_service(name: &str) -> Option<Self> {
            let wide = to_wide_null(OsStr::new(name));
            let raw = unsafe { OpenJobObjectW(JOB_OBJECT_QUERY | JOB_OBJECT_TERMINATE, 0, wide.as_ptr()) };
            OwnedHandle::new(raw).ok().map(|handle| Self { handle })
        }

        fn assign_process(&self, process: &OwnedHandle) -> io::Result<()> {
            let ok = unsafe { AssignProcessToJobObject(self.handle.raw(), process.raw()) };
            if ok == 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        }

        fn active_processes(&self) -> Option<u32> {
            let mut info: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { zeroed() };
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle.raw(),
                    JobObjectBasicAccountingInformation,
                    (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    null_mut(),
                )
            };
            (ok != 0).then_some(info.ActiveProcesses)
        }

        fn process_ids(&self) -> Vec<u32> {
            // Far more than one run starts; a longer list is cut off and seen next time.
            const MAX: usize = 1024;
            let bytes = size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() + MAX * size_of::<usize>();
            let mut buffer = vec![0usize; bytes.div_ceil(size_of::<usize>())];
            let list = buffer.as_mut_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            unsafe {
                QueryInformationJobObject(
                    self.handle.raw(),
                    JobObjectBasicProcessIdList,
                    list.cast(),
                    bytes as u32,
                    null_mut(),
                );
                let count = ((*list).NumberOfProcessIdsInList as usize).min(MAX);
                let first = std::ptr::addr_of!((*list).ProcessIdList).cast::<usize>();
                (0..count).map(|index| *first.add(index) as u32).collect()
            }
        }

        fn terminate_and_wait(&self, process: &OwnedHandle, timeout: Duration) {
            unsafe {
                TerminateJobObject(self.handle.raw(), 1);
            }
            let deadline = Instant::now() + timeout;
            let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            unsafe {
                WaitForSingleObject(process.raw(), wait_ms);
            }
            while Instant::now() < deadline {
                match self.active_processes() {
                    Some(0) | None => break,
                    Some(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        }
    }

    /// A run's job, and the processes that may have started outside it.
    struct Watch {
        job: OwnedJob,
        descendants: Mutex<Descendants>,
    }

    impl Watch {
        /// Short enough to see a parent before it exits, cheap enough to run per run.
        const INTERVAL: Duration = Duration::from_millis(100);

        fn descendants(&self) -> std::sync::MutexGuard<'_, Descendants> {
            self.descendants.lock().unwrap_or_else(|poison| poison.into_inner())
        }

        fn sample(&self) {
            let mut descendants = self.descendants();
            descendants.sample(&self.job.process_ids());
        }
    }

    /// The processes the one sampling thread follows.
    static WATCHED: Mutex<Vec<Weak<Watch>>> = Mutex::new(Vec::new());

    /// Has `watch` sampled for as long as its control keeps it.
    fn follow_in_background(watch: &Arc<Watch>) {
        static SAMPLER: Once = Once::new();
        watched().push(Arc::downgrade(watch));
        SAMPLER.call_once(|| {
            std::thread::spawn(|| {
                loop {
                    let live: Vec<Arc<Watch>> = {
                        let mut all = watched();
                        all.retain(|watch| watch.strong_count() > 0);
                        all.iter().filter_map(Weak::upgrade).collect()
                    };
                    sample_together(&live, process_descendants::snapshot);
                    drop(live);
                    std::thread::sleep(Watch::INTERVAL);
                }
            });
        });
    }

    fn watched() -> std::sync::MutexGuard<'static, Vec<Weak<Watch>>> {
        WATCHED.lock().unwrap_or_else(|poison| poison.into_inner())
    }

    /// Samples every watch against one list of the machine's processes. Taking that list is
    /// the costly part (tens of milliseconds with several hundred processes), so its cost
    /// must not grow with the number of runs and sessions.
    fn sample_together(watches: &[Arc<Watch>], snapshot: impl FnOnce() -> Vec<(u32, u32)>) {
        if watches.is_empty() {
            return;
        }
        let noted: Vec<_> = watches
            .iter()
            .map(|watch| {
                let mut descendants = watch.descendants();
                let finished = descendants.note(&watch.job.process_ids());
                (descendants, finished)
            })
            .collect();
        let processes = snapshot();
        for (mut descendants, finished) in noted {
            descendants.follow(&processes, finished);
        }
    }

    pub(crate) struct OwnedProcessControl {
        child_pid: u32,
        watch: Arc<Watch>,
        process: OwnedHandle,
        terminated: AtomicBool,
    }

    impl OwnedProcessControl {
        pub(crate) fn pid(&self) -> u32 {
            self.child_pid
        }

        pub(crate) fn terminate_and_reap(&self, timeout: Duration) {
            if !self.terminated.swap(true, Ordering::AcqRel) {
                let deadline = Instant::now() + timeout;
                // Before the job goes, while the parents of anything outside it are known.
                self.watch.sample();
                self.watch.job.terminate_and_wait(&self.process, timeout);
                loop {
                    self.watch.sample();
                    if !self.watch.descendants().terminate() || Instant::now() >= deadline {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }

        pub(crate) fn wait_for_exit(&self, timeout: Duration) -> io::Result<Option<u32>> {
            let wait_ms = timeout.as_millis().min(u32::MAX as u128) as u32;
            let waited = unsafe { WaitForSingleObject(self.process.raw(), wait_ms) };
            if waited != WAIT_OBJECT_0 {
                return Ok(None);
            }
            let mut exit_code = 0u32;
            let ok = unsafe { GetExitCodeProcess(self.process.raw(), &mut exit_code) };
            if ok == 0 {
                return Err(io::Error::last_os_error());
            }
            if exit_code == STILL_ACTIVE as u32 {
                Ok(None)
            } else {
                Ok(Some(exit_code))
            }
        }
    }

    impl Drop for OwnedProcessControl {
        fn drop(&mut self) {
            self.terminate_and_reap(TERMINATE_TIMEOUT);
        }
    }

    pub(crate) struct OwnedStdioProcess {
        pub(crate) control: Arc<OwnedProcessControl>,
        pub(crate) stdin: File,
        pub(crate) stdout: File,
    }

    pub(crate) fn spawn_owned_stdio_process(
        exe: &Path,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> io::Result<OwnedStdioProcess> {
        spawn_owned_stdio_process_with(exe, args, working_dir, &[])
    }

    /// The same, with variables set over the ones the process inherits.
    pub(crate) fn spawn_owned_stdio_process_with(
        exe: &Path,
        args: &[String],
        working_dir: Option<&Path>,
        set: &[(&str, &str)],
    ) -> io::Result<OwnedStdioProcess> {
        let working_dir_wide = match working_dir {
            Some(dir) => {
                if !dir.is_absolute() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Working directory must be an absolute path.",
                    ));
                }
                let meta = std::fs::metadata(dir)?;
                if !meta.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "Working directory must be an existing directory.",
                    ));
                }
                Some(to_wide_null(dir.as_os_str()))
            }
            None => None,
        };

        let mut job = OwnedJob::new()?;
        let (stdin_read, stdin_write) = create_pipe_child_reads()?;
        let (stdout_read, stdout_write) = create_pipe_child_writes()?;
        let stderr_nul = open_inheritable_nul_write()?;

        let exe_wide = to_wide_null(exe.as_os_str());
        let mut cmdline_wide = build_command_line_args(exe.as_os_str(), args);
        let env_block = build_env_block(set);
        let current_dir_ptr = working_dir_wide
            .as_ref()
            .map_or(null(), |wide| wide.as_ptr());

        let inherit_handles = [stdin_read.raw(), stdout_write.raw(), stderr_nul.raw()];
        let jobs = [job.handle.raw()];
        let mut proc_info: PROCESS_INFORMATION = unsafe { zeroed() };
        let mut born_in_job = true;
        // Windows answers access denied to creating a packaged (Store) executable inside a job.
        // The answer does not say that this is why, so any such refusal is retried without the
        // job and assigned afterwards. A process made that way is left suspended for good if Core
        // dies before the assignment.
        loop {
            let jobs: &[HANDLE] = if born_in_job { &jobs } else { &[] };
            let attr_list = ProcThreadAttrList::new(&inherit_handles, jobs)?;

            let mut startup_ex: STARTUPINFOEXW = unsafe { zeroed() };
            startup_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup_ex.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup_ex.StartupInfo.hStdInput = stdin_read.raw();
            startup_ex.StartupInfo.hStdOutput = stdout_write.raw();
            startup_ex.StartupInfo.hStdError = stderr_nul.raw();
            startup_ex.lpAttributeList = attr_list.as_ptr();

            let created = unsafe {
                CreateProcessW(
                    exe_wide.as_ptr(),
                    cmdline_wide.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | CREATE_UNICODE_ENVIRONMENT
                        | EXTENDED_STARTUPINFO_PRESENT,
                    env_block.as_ptr().cast(),
                    current_dir_ptr,
                    &startup_ex.StartupInfo,
                    &mut proc_info,
                )
            };
            if created != 0 {
                break;
            }
            // Read before anything else can overwrite it.
            let error = unsafe { GetLastError() };
            if !born_in_job || error != ERROR_ACCESS_DENIED {
                return Err(io::Error::from_raw_os_error(error as i32));
            }
            born_in_job = false;
            // The refused attempt leaves its job unable to take the process. Its replacement is
            // made now, while there is no process that a failure here would strand.
            job = OwnedJob::new()?;
        }
        // Close child-side stdio handles in parent immediately so EOF is observed and no handle leaks.
        drop(stdin_read);
        drop(stdout_write);
        drop(stderr_nul);
        let process = OwnedHandle::new(proc_info.hProcess)?;
        let thread = OwnedHandle::new(proc_info.hThread)?;
        let child_pid = proc_info.dwProcessId;

        if !born_in_job && let Err(err) = job.assign_process(&process) {
            unsafe {
                TerminateProcess(process.raw(), 1);
                WaitForSingleObject(process.raw(), 2000);
            }
            return Err(err);
        }

        let watch = Arc::new(Watch {
            job,
            descendants: Mutex::default(),
        });
        watch.sample();
        let prev_suspend = unsafe { ResumeThread(thread.raw()) };
        drop(thread);
        if prev_suspend == u32::MAX {
            let err = io::Error::last_os_error();
            watch.job.terminate_and_wait(&process, TERMINATE_TIMEOUT);
            return Err(err);
        }
        // Ends with the control: it holds the only lasting reference.
        follow_in_background(&watch);

        let stdin = unsafe { File::from_raw_handle(stdin_write.into_raw().cast()) };
        let stdout = unsafe { File::from_raw_handle(stdout_read.into_raw().cast()) };
        let control = Arc::new(OwnedProcessControl {
            child_pid,
            watch,
            process,
            terminated: AtomicBool::new(false),
        });
        Ok(OwnedStdioProcess {
            control,
            stdin,
            stdout,
        })
    }

    /// A service Core started: what identifies the process again after a restart.
    pub(crate) struct ServiceProcess {
        pub(crate) pid: u32,
        pub(crate) created: u64,
    }

    fn created_at(process: HANDLE) -> Option<u64> {
        let mut created: FILETIME = unsafe { zeroed() };
        let (mut ended, mut kernel, mut user) = (created, created, created);
        let ok = unsafe { GetProcessTimes(process, &mut created, &mut ended, &mut kernel, &mut user) };
        (ok != 0).then(|| (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
    }

    fn open_inheritable(file: &File) -> io::Result<()> {
        use std::os::windows::io::AsRawHandle;
        let ok = unsafe { SetHandleInformation(file.as_raw_handle().cast(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) };
        if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
    }

    /// Starts `exe` outside every run: parented to Core, in a named job of its own,
    /// with its output appended to `log`. `on_exit` gets the exit code.
    pub(crate) fn spawn_service(
        exe: &Path,
        args: &[String],
        working_dir: &Path,
        job_name: &str,
        log: &Path,
        on_exit: impl FnOnce(u32) + Send + 'static,
    ) -> io::Result<ServiceProcess> {
        use std::os::windows::io::AsRawHandle;
        let cwd = to_wide_null(working_dir.as_os_str());
        let exe_wide = to_wide_null(exe.as_os_str());
        let env_block = build_sanitized_env_block();
        let job = OwnedJob::service(job_name)?;
        let stdin = File::open("NUL")?;
        let output = std::fs::OpenOptions::new().create(true).append(true).open(log)?;
        open_inheritable(&stdin)?;
        open_inheritable(&output)?;
        let inherited = [stdin.as_raw_handle().cast(), output.as_raw_handle().cast()];
        let attr_list = ProcThreadAttrList::new(&inherited, &[])?;

        let mut startup_ex: STARTUPINFOEXW = unsafe { zeroed() };
        startup_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup_ex.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
        startup_ex.StartupInfo.hStdInput = inherited[0];
        startup_ex.StartupInfo.hStdOutput = inherited[1];
        startup_ex.StartupInfo.hStdError = inherited[1];
        startup_ex.lpAttributeList = attr_list.as_ptr();

        // Core can itself sit in a job that kills its members when it closes, which would
        // take the service with it. Leaving that job needs the job's consent; without it
        // the service starts inside, and only a Core that lives on keeps it alive.
        let base = CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT
            | EXTENDED_STARTUPINFO_PRESENT;
        let mut proc_info: PROCESS_INFORMATION = unsafe { zeroed() };
        let mut created = 0;
        for flags in [base | CREATE_BREAKAWAY_FROM_JOB, base] {
            let mut cmdline = build_command_line_args(exe.as_os_str(), args);
            created = unsafe {
                CreateProcessW(
                    exe_wide.as_ptr(), cmdline.as_mut_ptr(), null(), null(), 1, flags,
                    env_block.as_ptr().cast(), cwd.as_ptr(), &startup_ex.StartupInfo, &mut proc_info,
                )
            };
            if created != 0 || unsafe { GetLastError() } != ERROR_ACCESS_DENIED {
                break;
            }
        }
        drop(attr_list);
        if created == 0 {
            return Err(io::Error::last_os_error());
        }
        let process = OwnedHandle::new(proc_info.hProcess)?;
        let thread = OwnedHandle::new(proc_info.hThread)?;
        let pid = proc_info.dwProcessId;
        let created = created_at(process.raw()).unwrap_or(0);
        if let Err(error) = job.assign_process(&process) {
            unsafe {
                TerminateProcess(process.raw(), 1);
                WaitForSingleObject(process.raw(), 2000);
            }
            return Err(error);
        }
        if unsafe { ResumeThread(thread.raw()) } == u32::MAX {
            let error = io::Error::last_os_error();
            unsafe {
                TerminateJobObject(job.handle.raw(), 1);
            }
            return Err(error);
        }
        drop(thread);
        // The job outlives this handle for as long as one of its processes runs.
        drop(job);
        std::thread::spawn(move || {
            unsafe {
                WaitForSingleObject(process.raw(), u32::MAX);
            }
            let mut code = 0u32;
            unsafe {
                GetExitCodeProcess(process.raw(), &mut code);
            }
            on_exit(code);
        });
        Ok(ServiceProcess { pid, created })
    }

    #[cfg(test)]
    mod sampling_tests {
        use super::*;

        #[test]
        fn one_pass_takes_one_process_list_however_many_runs_it_follows() {
            let watches: Vec<Arc<Watch>> = (0..3)
                .map(|_| Arc::new(Watch { job: OwnedJob::new().unwrap(), descendants: Mutex::default() }))
                .collect();
            let mut taken = 0;
            sample_together(&watches, || {
                taken += 1;
                process_descendants::snapshot()
            });
            assert_eq!(taken, 1);
            sample_together(&[], || unreachable!("nothing to follow"));
        }
    }

    /// When the process with this id was started, which with the id names it.
    pub(crate) fn created_time(pid: u32) -> Option<u64> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION;
        let process = OwnedHandle::new(unsafe { OpenProcess(access, 0, pid) }).ok()?;
        created_at(process.raw())
    }

    /// Whether the process Core started at `created` is still the one with this id.
    pub(crate) fn service_alive(pid: u32, created: u64) -> bool {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        let Ok(process) = OwnedHandle::new(unsafe { OpenProcess(access, 0, pid) }) else {
            return false;
        };
        created_at(process.raw()) == Some(created)
            && unsafe { WaitForSingleObject(process.raw(), 0) } != WAIT_OBJECT_0
    }

    /// Stops a service, its job's members and whatever escaped the job. `true` once
    /// the process is gone.
    pub(crate) fn stop_service(pid: u32, created: u64, job_name: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        let mut descendants = Descendants::default();
        let job = OwnedJob::open_service(job_name);
        // Before anything goes, while the parents of what escapes the job are known.
        descendants.sample(&job.as_ref().map_or_else(|| vec![pid], OwnedJob::process_ids));
        if let Some(job) = &job {
            unsafe {
                TerminateJobObject(job.handle.raw(), 1);
            }
        } else if service_alive(pid, created) {
            let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
            if let Ok(process) = OwnedHandle::new(unsafe { OpenProcess(access, 0, pid) })
                && created_at(process.raw()) == Some(created)
            {
                unsafe {
                    TerminateProcess(process.raw(), 1);
                }
            }
        }
        loop {
            descendants.sample(&job.as_ref().map_or_else(Vec::new, OwnedJob::process_ids));
            let running = descendants.terminate();
            if (!running && !service_alive(pid, created)) || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        !service_alive(pid, created)
    }

    pub(super) struct OwnedWorker {
        pub(super) child_pid: u32,
        pub(super) grandchild_pid: u32,
        job: OwnedJob,
        process: OwnedHandle,
        terminated: bool,
    }

    impl OwnedWorker {
        pub(super) fn spawn_synthetic() -> io::Result<Self> {
            let job = OwnedJob::new()?;
            let exe = env::current_exe()?;
            let (read_pipe, write_pipe) = create_pipe_child_writes()?;

            let exe_wide = to_wide_null(exe.as_os_str());
            let mut cmdline_wide = build_command_line(exe.as_os_str(), SYNTHETIC_WORKER_ARG);
            let env_block = build_sanitized_env_block();

            let inherit_handles = [write_pipe.raw()];
            let jobs = [job.handle.raw()];
            let attr_list = ProcThreadAttrList::new(&inherit_handles, &jobs)?;

            let mut startup_ex: STARTUPINFOEXW = unsafe { zeroed() };
            startup_ex.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup_ex.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup_ex.StartupInfo.hStdOutput = write_pipe.raw();
            startup_ex.StartupInfo.hStdInput = null_mut();
            startup_ex.StartupInfo.hStdError = null_mut();
            startup_ex.lpAttributeList = attr_list.as_ptr();

            let mut proc_info: PROCESS_INFORMATION = unsafe { zeroed() };
            let created = unsafe {
                CreateProcessW(
                    exe_wide.as_ptr(),
                    cmdline_wide.as_mut_ptr(),
                    null(),
                    null(),
                    1,
                    CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | CREATE_UNICODE_ENVIRONMENT
                        | EXTENDED_STARTUPINFO_PRESENT,
                    env_block.as_ptr().cast(),
                    null(),
                    &startup_ex.StartupInfo,
                    &mut proc_info,
                )
            };
            drop(attr_list);
            // Close the parent's copy of the write end immediately so EOF is observed if the child exits early.
            drop(write_pipe);
            if created == 0 {
                return Err(io::Error::last_os_error());
            }

            let process = OwnedHandle::new(proc_info.hProcess)?;
            let thread = OwnedHandle::new(proc_info.hThread)?;
            let child_pid = proc_info.dwProcessId;

            let prev_suspend = unsafe { ResumeThread(thread.raw()) };
            // Primary thread handle is no longer needed once resumed.
            drop(thread);
            if prev_suspend == u32::MAX {
                let err = io::Error::last_os_error();
                job.terminate_and_wait(&process, TERMINATE_TIMEOUT);
                return Err(err);
            }

            // Ownership of read_pipe transfers to File, which closes the handle on drop.
            let pipe_file = unsafe { File::from_raw_handle(read_pipe.into_raw().cast()) };
            let mut line = String::new();
            let read_result = BufReader::new(pipe_file).read_line(&mut line);
            let grandchild_pid = match read_result.and_then(|_| parse_handshake(&line, child_pid)) {
                Ok(pid) => pid,
                Err(err) => {
                    job.terminate_and_wait(&process, TERMINATE_TIMEOUT);
                    return Err(err);
                }
            };

            Ok(Self {
                child_pid,
                grandchild_pid,
                job,
                process,
                terminated: false,
            })
        }

        pub(super) fn terminate_and_reap(&mut self, timeout: Duration) {
            if !self.terminated {
                self.job.terminate_and_wait(&self.process, timeout);
                self.terminated = true;
            }
        }
    }

    impl Drop for OwnedWorker {
        fn drop(&mut self) {
            self.terminate_and_reap(TERMINATE_TIMEOUT);
        }
    }

    pub(super) fn current_process_handle_count() -> io::Result<u32> {
        let mut count = 0u32;
        let ok = unsafe { GetProcessHandleCount(GetCurrentProcess(), &mut count) };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(count)
        }
    }

    fn open_inheritable_nul_write() -> io::Result<OwnedHandle> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let nul_wide: [u16; 4] = [b'N' as u16, b'U' as u16, b'L' as u16, 0];
        let raw = unsafe {
            CreateFileW(
                nul_wide.as_ptr(),
                FILE_GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                &sa,
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                null_mut(),
            )
        };
        OwnedHandle::new(raw)
    }

    fn create_pipe_child_writes() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read_raw: HANDLE = null_mut();
        let mut write_raw: HANDLE = null_mut();
        let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, &sa, 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let read_handle = OwnedHandle::new(read_raw)?;
        let write_handle = OwnedHandle::new(write_raw)?;
        let no_inherit = unsafe {
            SetHandleInformation(read_handle.raw(), HANDLE_FLAG_INHERIT, 0)
        };
        if no_inherit == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((read_handle, write_handle))
    }

    fn create_pipe_child_reads() -> io::Result<(OwnedHandle, OwnedHandle)> {
        let sa = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read_raw: HANDLE = null_mut();
        let mut write_raw: HANDLE = null_mut();
        let ok = unsafe { CreatePipe(&mut read_raw, &mut write_raw, &sa, 0) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let read_handle = OwnedHandle::new(read_raw)?;
        let write_handle = OwnedHandle::new(write_raw)?;
        let no_inherit = unsafe {
            SetHandleInformation(write_handle.raw(), HANDLE_FLAG_INHERIT, 0)
        };
        if no_inherit == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((read_handle, write_handle))
    }

    fn to_wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }

    fn build_command_line(exe: &OsStr, arg: &str) -> Vec<u16> {
        let mut wide = Vec::new();
        wide.push(b'"' as u16);
        wide.extend(exe.encode_wide());
        wide.push(b'"' as u16);
        wide.push(b' ' as u16);
        wide.extend(arg.encode_utf16());
        wide.push(0);
        wide
    }

    fn build_command_line_args(exe: &OsStr, args: &[String]) -> Vec<u16> {
        let mut wide = Vec::new();
        wide.push(b'"' as u16);
        wide.extend(exe.encode_wide());
        wide.push(b'"' as u16);
        for arg in args {
            wide.push(b' ' as u16);
            push_windows_arg(&mut wide, arg);
        }
        wide.push(0);
        wide
    }

    fn push_windows_arg(buf: &mut Vec<u16>, arg: &str) {
        let needs_quotes = arg.is_empty() || arg.chars().any(|c| c == ' ' || c == '\t' || c == '"');
        if !needs_quotes {
            buf.extend(arg.encode_utf16());
            return;
        }
        buf.push(b'"' as u16);
        let mut backslashes = 0usize;
        for ch in arg.chars() {
            if ch == '\\' {
                backslashes += 1;
            } else if ch == '"' {
                for _ in 0..(backslashes * 2 + 1) {
                    buf.push(b'\\' as u16);
                }
                buf.push(b'"' as u16);
                backslashes = 0;
            } else {
                for _ in 0..backslashes {
                    buf.push(b'\\' as u16);
                }
                backslashes = 0;
                let mut tmp = [0u16; 2];
                buf.extend_from_slice(ch.encode_utf16(&mut tmp));
            }
        }
        for _ in 0..(backslashes * 2) {
            buf.push(b'\\' as u16);
        }
        buf.push(b'"' as u16);
    }

    fn build_sanitized_env_block() -> Vec<u16> {
        build_env_block(&[])
    }

    fn build_env_block(set: &[(&str, &str)]) -> Vec<u16> {
        let mut entries: Vec<(Vec<u16>, Vec<u16>)> = env::vars_os()
            .filter(|(key, _)| !is_core_env_key(key))
            .filter(|(key, _)| !set.iter().any(|(name, _)| key.eq_ignore_ascii_case(name)))
            .chain(set.iter().map(|(name, value)| (name.into(), value.into())))
            .map(|(key, val)| {
                let sort_key: Vec<u16> = key
                    .to_string_lossy()
                    .to_ascii_uppercase()
                    .encode_utf16()
                    .collect();
                let mut pair: Vec<u16> = key.encode_wide().collect();
                pair.push(b'=' as u16);
                pair.extend(val.encode_wide());
                pair.push(0);
                (sort_key, pair)
            })
            .collect();
        entries.sort_by(|a, b| a.0.cmp(&b.0));

        let mut block = Vec::new();
        for (_, pair) in entries {
            block.extend(pair);
        }
        if block.is_empty() {
            block.push(0);
        }
        block.push(0);
        block
    }

    fn parse_handshake(line: &str, expected_child_pid: u32) -> io::Result<u32> {
        let mut parts = line.split_whitespace();
        let child: u32 = parts
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing child PID"))?;
        let grandchild: u32 = parts
            .next()
            .and_then(|value| value.parse().ok())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Missing grandchild PID"))?;
        if parts.next().is_some() || child != expected_child_pid {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Unexpected synthetic worker handshake",
            ));
        }
        Ok(grandchild)
    }
}

#[cfg(not(windows))]
mod platform {
    use std::fs::File;
    use std::io;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::Duration;

    pub(crate) struct OwnedProcessControl;

    impl OwnedProcessControl {
        pub(crate) fn pid(&self) -> u32 {
            0
        }

        pub(crate) fn terminate_and_reap(&self, _timeout: Duration) {}

        pub(crate) fn wait_for_exit(&self, _timeout: Duration) -> io::Result<Option<u32>> {
            Ok(None)
        }
    }

    pub(crate) struct OwnedStdioProcess {
        pub(crate) control: Arc<OwnedProcessControl>,
        pub(crate) stdin: File,
        pub(crate) stdout: File,
    }

    pub(crate) fn spawn_owned_stdio_process(
        exe: &Path,
        args: &[String],
        working_dir: Option<&Path>,
    ) -> io::Result<OwnedStdioProcess> {
        spawn_owned_stdio_process_with(exe, args, working_dir, &[])
    }

    pub(crate) fn spawn_owned_stdio_process_with(
        _exe: &Path,
        _args: &[String],
        _working_dir: Option<&Path>,
        _set: &[(&str, &str)],
    ) -> io::Result<OwnedStdioProcess> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Windows Job Object ownership is only supported on Windows",
        ))
    }

    pub(crate) struct ServiceProcess {
        pub(crate) pid: u32,
        pub(crate) created: u64,
    }

    pub(crate) fn spawn_service(
        _exe: &Path,
        _args: &[String],
        _working_dir: &Path,
        _job_name: &str,
        _log: &Path,
        _on_exit: impl FnOnce(u32) + Send + 'static,
    ) -> io::Result<ServiceProcess> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "Services are only supported on Windows"))
    }

    pub(crate) fn created_time(_pid: u32) -> Option<u64> {
        None
    }

    pub(crate) fn service_alive(_pid: u32, _created: u64) -> bool {
        false
    }

    pub(crate) fn stop_service(_pid: u32, _created: u64, _job_name: &str, _timeout: Duration) -> bool {
        true
    }

    pub(super) struct OwnedWorker {
        pub(super) child_pid: u32,
        pub(super) grandchild_pid: u32,
    }

    impl OwnedWorker {
        pub(super) fn spawn_synthetic() -> io::Result<Self> {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Windows Job Object ownership is only supported on Windows",
            ))
        }

        pub(super) fn terminate_and_reap(&mut self, _timeout: Duration) {}
    }

    pub(super) fn current_process_handle_count() -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "GetProcessHandleCount is only supported on Windows",
        ))
    }
}

pub(crate) use platform::{
    OwnedProcessControl, OwnedStdioProcess, created_time, service_alive, spawn_owned_stdio_process,
    spawn_owned_stdio_process_with, spawn_service, stop_service,
};
use platform::{OwnedWorker, current_process_handle_count};

/// Packaged (MSIX) executables start outside the job object of the process that runs
/// them. Needs the Store PowerShell; there is nothing to escape with otherwise.
#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const WINDOWS_POWERSHELL: &str = r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe";

    fn store_pwsh() -> Option<PathBuf> {
        let path = PathBuf::from(env::var_os("LOCALAPPDATA")?)
            .join(r"Microsoft\WindowsApps\Microsoft.PowerShell_8wekyb3d8bbwe\pwsh.exe");
        std::fs::symlink_metadata(&path).is_ok().then_some(path)
    }

    fn sleeper(pid_file: &Path) -> String {
        format!("Set-Content -LiteralPath '{}' -Value $PID; Start-Sleep -Seconds 40", pid_file.display())
    }

    fn pid_from(file: &Path) -> u32 {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(pid) = std::fs::read_to_string(file).ok().and_then(|text| text.trim().parse().ok()) {
                return pid;
            }
            assert!(Instant::now() < deadline, "the packaged process never started");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn alive(pid: u32) -> bool {
        let output = Command::new("tasklist")
            .args(["/fi", &format!("PID eq {pid}"), "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).contains(&format!("\"{pid}\""))
    }

    fn assert_exits(pid: u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while alive(pid) {
            if Instant::now() >= deadline {
                let _ = Command::new("taskkill").args(["/f", "/pid", &pid.to_string()]).output();
                panic!("process {pid} escaped the run that started it");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("grimoire-core-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A job member that starts the packaged process and stays up for `stay_secs`.
    fn launch(dir: &Path, pwsh: &Path, stay_secs: u32) -> platform::OwnedStdioProcess {
        std::fs::write(dir.join("sleep.ps1"), sleeper(&dir.join("pid.txt"))).unwrap();
        let script = format!(
            "Start-Process -NoNewWindow -FilePath '{}' -ArgumentList '-NoProfile','-ExecutionPolicy','Bypass','-File','{}'; Start-Sleep -Seconds {stay_secs}",
            pwsh.display(),
            dir.join("sleep.ps1").display(),
        );
        let args = ["-NoProfile".to_owned(), "-Command".to_owned(), script];
        spawn_owned_stdio_process(Path::new(WINDOWS_POWERSHELL), &args, Some(dir)).unwrap()
    }

    #[test]
    fn terminating_a_run_stops_packaged_children_but_not_unrelated_ones() {
        let Some(pwsh) = store_pwsh() else {
            eprintln!("skipped: the Store PowerShell is not installed");
            return;
        };
        let dir = scratch("cancel");
        let mut peer = Command::new(&pwsh)
            .args(["-NoProfile", "-Command", "Start-Sleep -Seconds 40"])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        let run = launch(&dir, &pwsh, 40);
        let escaped = pid_from(&dir.join("pid.txt"));
        std::thread::sleep(Duration::from_secs(1));

        run.control.terminate_and_reap(TERMINATE_TIMEOUT);

        assert_exits(escaped);
        assert!(peer.try_wait().unwrap().is_none(), "an unrelated process was stopped");
        peer.kill().unwrap();
        let _ = peer.wait();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn packaged_children_are_stopped_after_their_parent_has_exited() {
        let Some(pwsh) = store_pwsh() else {
            eprintln!("skipped: the Store PowerShell is not installed");
            return;
        };
        let dir = scratch("orphan");
        let run = launch(&dir, &pwsh, 3);
        let escaped = pid_from(&dir.join("pid.txt"));
        assert_eq!(run.control.wait_for_exit(Duration::from_secs(20)).unwrap().is_some(), true);

        run.control.terminate_and_reap(TERMINATE_TIMEOUT);

        assert_exits(escaped);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_packaged_executable_can_be_a_run() {
        let Some(pwsh) = store_pwsh() else {
            eprintln!("skipped: the Store PowerShell is not installed");
            return;
        };
        let args = ["-NoProfile".to_owned(), "-Command".to_owned(), "'ok'".to_owned()];
        let mut run = spawn_owned_stdio_process(&pwsh, &args, None).unwrap();
        let mut out = String::new();
        std::io::Read::read_to_string(&mut run.stdout, &mut out).unwrap();
        assert_eq!(out.trim(), "ok");
    }

    #[test]
    fn a_refusal_that_is_not_about_packaging_is_still_an_error() {
        // A directory is refused with access denied, with a job and without.
        let error = spawn_owned_stdio_process(&env::temp_dir(), &[], None).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::PermissionDenied, "{error}");
    }
}
