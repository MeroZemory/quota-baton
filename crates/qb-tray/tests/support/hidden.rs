//! 창을 띄우는 시험은 사용자의 화면에서 돌리지 않는다.
use std::ffi::c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn GetThreadDesktop(thread: u32) -> *mut c_void;
    fn GetUserObjectInformationW(
        object: *mut c_void,
        index: i32,
        out: *mut c_void,
        size: u32,
        needed: *mut u32,
    ) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
}

/// `tests/hidden_desktop.py`가 만든 데스크톱이 아니면 창을 만들기 전에 멈춘다.
pub fn require_hidden_desktop() -> anyhow::Result<()> {
    let mut name = [0u16; 128];
    let mut needed = 0;
    let known = unsafe {
        GetUserObjectInformationW(
            GetThreadDesktop(GetCurrentThreadId()),
            2, // UOI_NAME
            name.as_mut_ptr().cast(),
            size_of_val(&name) as u32,
            &mut needed,
        )
    } != 0;
    let name = String::from_utf16_lossy(&name);
    anyhow::ensure!(
        known && name.starts_with("qb-test-"),
        "this test opens windows; run it through crates/qb-tray/tests/hidden_desktop.py"
    );
    Ok(())
}
