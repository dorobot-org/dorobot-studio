//! The UI holds the only long-lived handle to its worker's kill-on-close job.
use std::{
    io,
    mem::{size_of, zeroed},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    ptr,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JobObjectBasicProcessIdList, JobObjectExtendedLimitInformation,
    QueryInformationJobObject, SetInformationJobObject, TerminateJobObject,
    JOBOBJECT_BASIC_PROCESS_ID_LIST, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

pub struct WorkerJob {
    pub name: String,
    handle: OwnedHandle,
}

impl WorkerJob {
    /// A venv redirector and its interpreter have different process handles.
    /// Wait on the actual Job members after a forced termination.
    pub fn terminate_and_wait(&self) -> io::Result<()> {
        use windows_sys::Win32::Foundation::{
            ERROR_INVALID_PARAMETER, ERROR_MORE_DATA, WAIT_OBJECT_0,
        };
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        let mut storage = vec![0usize; 16];
        let members = loop {
            let bytes = storage.len() * size_of::<usize>();
            let ok = unsafe {
                QueryInformationJobObject(
                    self.handle.as_raw_handle(),
                    JobObjectBasicProcessIdList,
                    storage.as_mut_ptr().cast(),
                    bytes as u32,
                    ptr::null_mut(),
                )
            };
            if ok != 0 {
                let list = unsafe { &*storage.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() };
                let n = list.NumberOfProcessIdsInList as usize;
                // Both count fields precede an aligned ULONG_PTR array.
                let base = std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList);
                if base + n * size_of::<usize>() > bytes {
                    return Err(io::Error::other("Invalid display Job process list"));
                }
                let ids = unsafe {
                    std::slice::from_raw_parts(
                        storage.as_ptr().cast::<u8>().add(base).cast::<usize>(),
                        n,
                    )
                };
                let mut handles = Vec::new();
                for id in ids {
                    let raw = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, *id as u32) };
                    if raw.is_null() {
                        let error = io::Error::last_os_error();
                        if error.raw_os_error() != Some(ERROR_INVALID_PARAMETER as i32) {
                            return Err(error);
                        }
                    } else {
                        handles.push(unsafe { OwnedHandle::from_raw_handle(raw) });
                    }
                }
                break handles;
            }
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(ERROR_MORE_DATA as i32) {
                return Err(error);
            }
            storage.resize(storage.len() * 2, 0);
        };
        if unsafe { TerminateJobObject(self.handle.as_raw_handle(), 1) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
        for handle in members {
            let remaining = deadline
                .saturating_duration_since(std::time::Instant::now())
                .as_millis() as u32;
            if unsafe { WaitForSingleObject(handle.as_raw_handle(), remaining) } != WAIT_OBJECT_0 {
                return Err(io::Error::other("Display Job member did not terminate"));
            }
        }
        Ok(())
    }
    pub fn create(slot: u64) -> io::Result<Self> {
        let name = format!("Local\\nexus-display-{}-{slot}", std::process::id());
        let wide: Vec<_> = name.encode_utf16().chain(Some(0)).collect();
        let raw = unsafe { CreateJobObjectW(ptr::null(), wide.as_ptr()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let ok = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { name, handle })
    }
}
