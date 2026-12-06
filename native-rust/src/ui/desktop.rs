use anyhow::Context;
use std::{io, path::Path};

pub(super) fn open_path(path: &Path) -> anyhow::Result<()> {
    opener::open(path).context("无法打开目录")
}

pub(super) fn open_authorization(candidate: &str) -> anyhow::Result<()> {
    let url = crate::webview_policy::explicit_external_url(candidate)?;
    anyhow::ensure!(
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("www.alipan.com" | "alipan.com" | "www.aliyundrive.com")
            )
            && url.port().is_none()
            && url.path() == "/o/oauth/authorize",
        "仅能打开阿里官方授权页面"
    );
    opener::open(url.as_str()).context("无法打开官方授权页面")
}

fn clipboard_text(value: &str) -> io::Result<Vec<u16>> {
    if value.contains('\0') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "复制内容不能包含空字符",
        ));
    }
    Ok(value.encode_utf16().chain(std::iter::once(0)).collect())
}

#[cfg(windows)]
pub(super) fn write_clipboard(owner: isize, value: &str) -> io::Result<()> {
    windows::write_clipboard(owner, &clipboard_text(value)?)
}

#[cfg(not(windows))]
pub(super) fn write_clipboard(_owner: isize, _value: &str) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "当前平台未实现系统剪贴板",
    ))
}

#[cfg(windows)]
mod windows {
    use std::{ffi::c_void, io, ptr};
    type Handle = *mut c_void;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn OpenClipboard(owner: Handle) -> i32;
        fn EmptyClipboard() -> i32;
        fn SetClipboardData(format: u32, memory: Handle) -> Handle;
        fn CloseClipboard() -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(memory: Handle) -> Handle;
        fn GlobalUnlock(memory: Handle) -> i32;
        fn GlobalFree(memory: Handle) -> Handle;
        fn SetLastError(error: u32);
        fn GetLastError() -> u32;
    }

    struct Memory(Handle);
    impl Drop for Memory {
        fn drop(&mut self) {
            // Ownership passes to Windows only after SetClipboardData succeeds.
            unsafe { GlobalFree(self.0) };
        }
    }

    struct Clipboard;
    impl Drop for Clipboard {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    pub(super) fn write_clipboard(owner: isize, value: &[u16]) -> io::Result<()> {
        if owner == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "窗口尚未就绪，无法复制",
            ));
        }
        let bytes = value
            .len()
            .checked_mul(size_of::<u16>())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "复制内容过长"))?;
        // Allocate before opening or clearing the clipboard to preserve its old data on failure.
        let memory = Memory(unsafe { GlobalAlloc(0x0002, bytes) });
        if memory.0.is_null() {
            return Err(io::Error::last_os_error());
        }
        let target = unsafe { GlobalLock(memory.0) };
        if target.is_null() {
            return Err(io::Error::last_os_error());
        }
        unsafe {
            ptr::copy_nonoverlapping(value.as_ptr(), target.cast::<u16>(), value.len());
            SetLastError(0);
            if GlobalUnlock(memory.0) == 0 {
                let error = GetLastError();
                if error != 0 {
                    return Err(io::Error::from_raw_os_error(error as i32));
                }
            }
        }
        if unsafe { OpenClipboard(owner as Handle) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let _clipboard = Clipboard;
        if unsafe { EmptyClipboard() } == 0 {
            return Err(io::Error::last_os_error());
        }
        if unsafe { SetClipboardData(13, memory.0) }.is_null() {
            return Err(io::Error::last_os_error());
        }
        std::mem::forget(memory);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_encodes_chinese_and_supplementary_characters_without_loss() {
        let source = "中文地址 https://例子.test/🎬";
        let encoded = clipboard_text(source).unwrap();
        assert_eq!(encoded.last(), Some(&0));
        assert_eq!(
            String::from_utf16(&encoded[..encoded.len() - 1]).unwrap(),
            source
        );
    }

    #[test]
    fn clipboard_rejects_embedded_nul_instead_of_silently_truncating() {
        assert_eq!(
            clipboard_text("a\0b").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
        assert_eq!(clipboard_text("").unwrap(), vec![0]);
    }

    #[cfg(windows)]
    #[test]
    fn clipboard_rejects_a_missing_window_before_changing_system_data() {
        assert_eq!(
            write_clipboard(0, "address").unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );
    }
}
