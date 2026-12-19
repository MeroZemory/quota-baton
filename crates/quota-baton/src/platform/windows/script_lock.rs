//! Cross-process installer/settings serialization. The script keeps the per-user
//! mutex for the whole binary mutation; only its verified direct child may borrow it.
use anyhow::{Result, bail, ensure};
use std::marker::PhantomData;
use std::rc::Rc;
use windows::{
    Win32::{
        Foundation::{
            CloseHandle, HANDLE, HLOCAL, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
        },
        Security::{
            Authorization::ConvertSidToStringSidW, GetTokenInformation, TOKEN_QUERY, TOKEN_USER,
            TokenUser,
        },
        System::{
            Diagnostics::ToolHelp::{
                CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                TH32CS_SNAPPROCESS,
            },
            Threading::{
                CreateMutexW, GetCurrentProcess, OpenMutexW, OpenProcessToken, ReleaseMutex,
                SYNCHRONIZATION_ACCESS_RIGHTS, WaitForSingleObject,
            },
        },
    },
    core::{PCWSTR, PWSTR},
};
pub(super) const BUSY: &str =
    "설정 변경 또는 설치 작업이 진행 중입니다. 작업을 마친 뒤 다시 시도하세요.";
struct Handle(HANDLE);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
struct Allocation(HLOCAL);
impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(self.0));
        }
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn user_sid() -> Result<String> {
    unsafe {
        let mut h = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut h)?;
        let token = Handle(h);
        let mut size = 0;
        let _ = GetTokenInformation(token.0, TokenUser, None, 0, &mut size);
        ensure!(size > 0, "cannot read user identity");
        let mut buf = vec![0usize; (size as usize).div_ceil(std::mem::size_of::<usize>())];
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            size,
            &mut size,
        )?;
        let user = &*buf.as_ptr().cast::<TOKEN_USER>();
        let mut sid = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut sid)?;
        let _allocation = Allocation(HLOCAL(sid.0.cast()));
        Ok(sid.to_string()?)
    }
}
fn parent_pid() -> Result<u32> {
    unsafe {
        let snapshot = Handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(snapshot.0, &mut entry)?;
        loop {
            if entry.th32ProcessID == std::process::id() {
                return Ok(entry.th32ParentProcessID);
            }
            if Process32NextW(snapshot.0, &mut entry).is_err() {
                break;
            }
        }
    }
    bail!("cannot determine parent process")
}
fn script_child(sid: &str) -> bool {
    let Ok(capability) = std::env::var("QB_SETTINGS_SCRIPT_CAPABILITY") else {
        return false;
    };
    let Ok(parent) = std::env::var("QB_SETTINGS_SCRIPT_PARENT") else {
        return false;
    };
    let Ok(parent) = parent.parse::<u32>() else {
        return false;
    };
    if parent == 0
        || capability.len() != 32
        || !capability.bytes().all(|b| b.is_ascii_hexdigit())
        || parent_pid().ok() != Some(parent)
    {
        return false;
    }
    let name = wide(&format!(
        "Global\\QuotaBatonSettingsChild-{sid}-{capability}"
    ));
    let Ok(handle) = (unsafe {
        OpenMutexW(
            SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0001),
            false,
            PCWSTR(name.as_ptr()),
        )
    }) else {
        return false;
    };
    let handle = Handle(handle);
    let result = unsafe { WaitForSingleObject(handle.0, 0) };
    if result == WAIT_OBJECT_0 || result == WAIT_ABANDONED {
        unsafe {
            let _ = ReleaseMutex(handle.0);
        }
    }
    result == WAIT_TIMEOUT
}
/// Holds all mutexes on the acquiring thread. Do not move it to another thread.
pub(super) struct Guard {
    handles: Vec<Handle>,
    _thread: PhantomData<Rc<()>>,
}
impl Drop for Guard {
    fn drop(&mut self) {
        for handle in self.handles.iter().rev() {
            unsafe {
                let _ = ReleaseMutex(handle.0);
            }
        }
    }
}
fn lock_named(name: &str) -> Result<Handle> {
    let name = wide(name);
    let handle = Handle(unsafe { CreateMutexW(None, false, PCWSTR(name.as_ptr())) }?);
    let result = unsafe { WaitForSingleObject(handle.0, 0) };
    if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
        bail!(BUSY);
    }
    Ok(handle)
}
#[cfg(test)]
fn acquire_named(name: &str) -> Result<Guard> {
    Ok(Guard {
        handles: vec![lock_named(name)?],
        _thread: PhantomData,
    })
}
#[cfg(not(test))]
pub(super) fn acquire() -> Result<Guard> {
    let sid = user_sid()?;
    let primary = format!("Global\\QuotaBatonSettings-{sid}");
    let mutation = format!("Global\\QuotaBatonSettingsMutation-{sid}");
    // The script owns primary. Acquire mutation first and only then verify its
    // still-live capability, so a child surviving a script crash stays excluded.
    if std::env::var_os("QB_SETTINGS_SCRIPT_CAPABILITY").is_some() {
        let child_guard = Guard {
            handles: vec![lock_named(&mutation)?],
            _thread: PhantomData,
        };
        if script_child(&sid) {
            return Ok(child_guard);
        }
        drop(child_guard);
    }
    let mut guard = Guard {
        handles: vec![lock_named(&primary)?],
        _thread: PhantomData,
    };
    guard.handles.push(lock_named(&mutation)?);
    Ok(guard)
}
#[cfg(test)]
pub(super) fn acquire() -> Result<Guard> {
    // Isolate existing tests; dedicated tests below exercise shared-name ordering.
    let _ = user_sid as fn() -> Result<String>;
    let _ = parent_pid as fn() -> Result<u32>;
    let _ = script_child as fn(&str) -> bool;
    acquire_named(&format!(
        "Local\\QB-settings-test-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn synthetic_mutex_excludes_another_thread_and_releases() -> Result<()> {
        let name = format!("Local\\QB-test-{:032x}", rand::random::<u128>());
        let guard = acquire_named(&name)?;
        let name2 = name.clone();
        assert!(
            std::thread::spawn(move || acquire_named(&name2).is_err())
                .join()
                .unwrap()
        );
        drop(guard);
        assert!(acquire_named(&name).is_ok());
        Ok(())
    }
    #[test]
    fn synthetic_mutex_excludes_child_process() -> Result<()> {
        let name = format!("Local\\QB-child-test-{:032x}", rand::random::<u128>());
        let _guard = acquire_named(&name)?;
        let output = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "platform::native::script_lock::tests::synthetic_mutex_child",
                "--ignored",
            ])
            .env("QB_TEST_SYNTHETIC_MUTEX", name)
            .output()?;
        assert!(output.status.success());
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed;"));
        Ok(())
    }
    #[test]
    #[ignore]
    fn synthetic_mutex_child() {
        let name = std::env::var("QB_TEST_SYNTHETIC_MUTEX").unwrap();
        assert!(acquire_named(&name).is_err());
    }
    #[test]
    fn surviving_borrowed_child_excludes_next_installer() -> Result<()> {
        let primary_name = format!("Local\\QB-primary-test-{:032x}", rand::random::<u128>());
        let mutation_name = format!("Local\\QB-mutation-test-{:032x}", rand::random::<u128>());
        let script = acquire_named(&primary_name)?;
        let child_name = mutation_name.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (finish_tx, finish_rx) = std::sync::mpsc::channel();
        let child = std::thread::spawn(move || {
            let _mutation = acquire_named(&child_name).unwrap();
            ready_tx.send(()).unwrap();
            finish_rx.recv().unwrap();
        });
        ready_rx.recv()?;
        drop(script); // Simulate the first script exiting before its child.
        let next_script = acquire_named(&primary_name)?;
        assert!(acquire_named(&mutation_name).is_err());
        finish_tx.send(())?;
        child.join().unwrap();
        assert!(acquire_named(&mutation_name).is_ok());
        drop(next_script);
        Ok(())
    }
}
