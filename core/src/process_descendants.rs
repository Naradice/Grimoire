//! Follows the processes a run starts, including those its job object does not hold.
//!
//! Windows starts packaged (MSIX) executables, such as the Store PowerShell, outside
//! the creator's job object, and they cannot be added to it afterwards. They keep
//! their parent process id, so Core finds them from the job's members and stops them
//! itself. A held process handle keeps an id from being reused while it is followed.

use std::collections::BTreeMap;
use std::mem::{size_of, zeroed};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
};

struct Followed {
    handle: OwnedHandle,
    created: u64,
}

impl Followed {
    fn open(pid: u32) -> Option<Self> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE;
        let raw = unsafe { OpenProcess(access, 0, pid) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: OpenProcess returned a handle that nothing else owns.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
        let (created, _) = times(&handle)?;
        Some(Self { handle, created })
    }

    fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(self.handle.as_raw_handle().cast(), 0) == WAIT_OBJECT_0 }
    }

    /// Whether a process created at `created` can have been started by this one.
    fn could_have_started(&self, created: u64) -> bool {
        created >= self.created
            && (!self.exited() || times(&self.handle).is_some_and(|(_, ended)| created <= ended))
    }
}

fn times(handle: &OwnedHandle) -> Option<(u64, u64)> {
    let mut created: FILETIME = unsafe { zeroed() };
    let mut ended: FILETIME = unsafe { zeroed() };
    let mut kernel: FILETIME = unsafe { zeroed() };
    let mut user: FILETIME = unsafe { zeroed() };
    let ok = unsafe {
        GetProcessTimes(handle.as_raw_handle().cast(), &mut created, &mut ended, &mut kernel, &mut user)
    };
    let value = |time: FILETIME| (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime);
    (ok != 0).then(|| (value(created), value(ended)))
}

/// `(process id, parent process id)` of every process on the machine.
pub(crate) fn snapshot() -> Vec<(u32, u32)> {
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Vec::new();
    }
    // SAFETY: a fresh snapshot handle, closed when this goes out of scope.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw.cast()) };
    let mut entry: PROCESSENTRY32W = unsafe { zeroed() };
    entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
    let mut found = Vec::new();
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle().cast(), &mut entry) };
    while more != 0 {
        found.push((entry.th32ProcessID, entry.th32ParentProcessID));
        more = unsafe { Process32NextW(snapshot.as_raw_handle().cast(), &mut entry) };
    }
    found
}

#[derive(Default)]
pub(crate) struct Descendants {
    followed: BTreeMap<u32, Followed>,
}

impl Descendants {
    /// Records the job's current members and everything they have started.
    pub(crate) fn sample(&mut self, members: &[u32]) {
        let finished = self.note(members);
        self.follow(&snapshot(), finished);
    }

    /// Records the members and names what has exited. The snapshot given to `follow` is
    /// taken after this, so it holds every child of those.
    pub(crate) fn note(&mut self, members: &[u32]) -> Vec<u32> {
        for &pid in members {
            if !self.followed.contains_key(&pid)
                && let Some(process) = Followed::open(pid)
            {
                self.followed.insert(pid, process);
            }
        }
        self.followed
            .iter()
            .filter(|(_, process)| process.exited())
            .map(|(&pid, _)| pid)
            .collect()
    }

    /// Adds what the followed processes started, then forgets the finished ones.
    pub(crate) fn follow(&mut self, processes: &[(u32, u32)], finished: Vec<u32>) {
        loop {
            let mut grew = false;
            for &(pid, parent) in processes {
                if self.followed.contains_key(&pid) || !self.followed.contains_key(&parent) {
                    continue;
                }
                if let Some(child) = Followed::open(pid)
                    && self.followed[&parent].could_have_started(child.created)
                {
                    self.followed.insert(pid, child);
                    grew = true;
                }
            }
            if !grew {
                break;
            }
        }
        for pid in finished {
            self.followed.remove(&pid);
        }
    }

    /// Stops every followed process that is still running; `true` if there was one.
    pub(crate) fn terminate(&self) -> bool {
        let mut running = false;
        for process in self.followed.values().filter(|process| !process.exited()) {
            running = true;
            unsafe {
                TerminateProcess(process.handle.as_raw_handle().cast(), 1);
            }
        }
        running
    }
}
