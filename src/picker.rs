use std::{io, path::PathBuf};

// None opens an existing source. Some(name) proposes a destination in Save As.
#[cfg(windows)]
pub fn choose(save_as: Option<&str>) -> io::Result<Option<PathBuf>> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows_sys::Win32::UI::{Controls::Dialogs::*, Input::KeyboardAndMouse::GetActiveWindow};
    let mut path = vec![0u16; 32768];
    if let Some(name) = save_as {
        // A server-supplied suggestion must never set the local directory or a drive.
        let safe: String = name
            .chars()
            .map(|c| {
                if c.is_control() || r#"<>:"/\|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        for (slot, c) in path.iter_mut().take(32767).zip(safe.encode_utf16()) {
            *slot = c;
        }
    }
    let title: Vec<u16> = if save_as.is_some() {
        "Download file as\0"
    } else {
        "Select file to upload\0"
    }
    .encode_utf16()
    .collect();
    let filter: Vec<u16> = "All files\0*.*\0\0".encode_utf16().collect();
    // SAFETY: called on the window thread. Buffers remain live for the entire
    // modal call, and nMaxFile is the writable UTF-16 capacity.
    unsafe {
        let mut dialog = OPENFILENAMEW {
            lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
            hwndOwner: GetActiveWindow(),
            lpstrTitle: title.as_ptr(),
            lpstrFilter: filter.as_ptr(),
            lpstrFile: path.as_mut_ptr(),
            nMaxFile: path.len() as u32,
            Flags: OFN_EXPLORER
                | OFN_NOCHANGEDIR
                | OFN_PATHMUSTEXIST
                | OFN_HIDEREADONLY
                | if save_as.is_some() {
                    OFN_OVERWRITEPROMPT
                } else {
                    OFN_FILEMUSTEXIST
                },
            ..Default::default()
        };
        let ok = if save_as.is_some() {
            GetSaveFileNameW(&mut dialog)
        } else {
            GetOpenFileNameW(&mut dialog)
        };
        if ok == 0 {
            return match CommDlgExtendedError() {
                0 => Ok(None),
                code => Err(io::Error::other(format!("File dialog failed ({code:#x})"))),
            };
        }
    }
    let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
    Ok(Some(OsString::from_wide(&path[..end]).into()))
}

#[cfg(not(windows))]
pub fn choose(save_as: Option<&str>) -> io::Result<Option<PathBuf>> {
    use std::process::Command;
    #[cfg(target_os = "macos")]
    let output = {
        let mut cmd = Command::new("osascript");
        if let Some(name) = save_as {
            cmd.args([
                "-e",
                "on run argv",
                "-e",
                "return POSIX path of (choose file name default name (item 1 of argv))",
                "-e",
                "end run",
                "--",
                name,
            ]);
        } else {
            cmd.args(["-e", "POSIX path of (choose file)"]);
        }
        cmd.output()?
    };
    #[cfg(not(target_os = "macos"))]
    let output = {
        let mut cmd = Command::new("zenity");
        cmd.arg("--file-selection");
        if let Some(name) = save_as {
            cmd.args(["--save", "--confirm-overwrite"])
                .arg(format!("--filename={name}"));
        }
        cmd.output()
            .map_err(|e| io::Error::other(format!("Could not open Zenity file picker. {e}")))?
    };
    if !output.status.success() {
        let message = String::from_utf8_lossy(&output.stderr);
        if message.contains("(-128)")
            || (output.status.code() == Some(1) && message.trim().is_empty())
        {
            return Ok(None);
        }
        return Err(io::Error::other(message.into_owned()));
    }
    let path = String::from_utf8(output.stdout).map_err(io::Error::other)?;
    Ok(Some(path.strip_suffix('\n').unwrap_or(&path).into()))
}
