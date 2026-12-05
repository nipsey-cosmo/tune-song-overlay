//! The few system calls outside audio capture and the overlay that differ between Windows
//! and macOS: an error box, opening a URL, and showing a file in the file manager.

pub use imp::{error_box, open_url, reveal};

#[cfg(windows)]
mod imp {
    /// A modal error box with no owner window. It returns when the user closes it.
    pub fn error_box(msg: &str) {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
        // SAFETY: a plain modal message box with no owner window.
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(msg),
                &HSTRING::from("Tune"),
                MB_OK | MB_ICONERROR,
            )
        };
    }

    /// Opens a URL in the default browser. Call it from a command with no `async`.
    pub fn open_url(url: &str) -> Result<(), String> {
        shell_open(url, "")
    }

    /// Shows a file selected in Explorer. Call it from a command with no `async`.
    pub fn reveal(path: &str) -> Result<(), String> {
        shell_open("explorer.exe", &format!("/select,\"{path}\""))
    }

    /// Opens a file or a URL as Explorer does. Call it from a command with no `async`: the
    /// main thread has the COM apartment that the shell wants.
    fn shell_open(file: &str, params: &str) -> Result<(), String> {
        use windows::core::{w, HSTRING, PCWSTR};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        // SAFETY: the strings live until the call returns.
        let result = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                &HSTRING::from(file),
                &HSTRING::from(params),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // The shell returns a number above 32 for success.
        if result.0 as usize > 32 {
            Ok(())
        } else {
            Err(format!("couldn't open {file}"))
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::process::Command;

    /// A modal alert from `osascript`, so there is no AppKit code here. It returns when the
    /// user closes it. The message goes in as an argument, so it needs no escaping.
    pub fn error_box(msg: &str) {
        let shown = Command::new("/usr/bin/osascript")
            .args([
                "-e",
                "on run argv",
                "-e",
                "display alert \"Tune\" message (item 1 of argv) as critical",
                "-e",
                "end run",
                msg,
            ])
            .status();
        if let Err(e) = shown {
            eprintln!("couldn't show the error box: {e}");
        }
    }

    /// Opens a URL in the default browser.
    pub fn open_url(url: &str) -> Result<(), String> {
        open(&[url])
    }

    /// Shows a file selected in Finder.
    pub fn reveal(path: &str) -> Result<(), String> {
        open(&["-R", path])
    }

    fn open(args: &[&str]) -> Result<(), String> {
        let status = Command::new("/usr/bin/open")
            .args(args)
            .status()
            .map_err(|e| format!("couldn't run open: {e}"))?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("couldn't open {}", args.join(" ")))
        }
    }
}
