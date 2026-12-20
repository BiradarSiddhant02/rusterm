use crate::Server;
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

pub(crate) fn client(program: &str, server: &Server) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
    }
    if let Some(key) = &server.identity {
        cmd.arg("-i").arg(format!("~/.ssh/{key}"));
    }
    cmd.args([
        "-oBatchMode=yes",
        "-oStrictHostKeyChecking=yes",
        "-oUpdateHostKeys=no",
        "-oConnectTimeout=8",
        "-oServerAliveInterval=10",
        "-oServerAliveCountMax=1",
        if program == "ssh" { "-p" } else { "-P" },
        &server.port.to_string(),
        "-o",
        &format!("User={}", server.user),
    ]);
    cmd
}

pub(crate) fn host(server: &Server) -> String {
    if server.host.contains(':') {
        format!("[{}]", server.host)
    } else {
        server.host.clone()
    }
}

fn scp(cmd: &mut Command, host: &str, remote: &str, local: &Path, upload: bool) -> io::Result<()> {
    if !remote.starts_with('/') || remote.chars().any(char::is_control) {
        return Err(io::Error::other("Expected an absolute remote file path."));
    }
    // OpenSSH uses SFTP by default. Quote glob characters in download sources
    // so a filename cannot select multiple files. No shell is invoked.
    let mut spec = format!("{host}:");
    for c in remote.chars() {
        if !upload && "\\*?[]".contains(c) {
            spec.push('\\');
        }
        spec.push(c);
    }
    cmd.args(["-B", "-q", "--"]);
    if upload {
        cmd.arg(local).arg(spec);
    } else {
        cmd.arg(spec).arg(local);
    }
    let output = cmd.stdin(Stdio::null()).output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "SCP failed ({}). {}",
            output.status,
            detail.trim()
        )));
    }
    Ok(())
}

pub struct Job {
    pub directory: String,
    pub name: String,
    pub local: PathBuf,
    pub upload: bool,
}

impl Job {
    pub fn run(&self, server: Option<&Server>) -> io::Result<String> {
        if self.name.is_empty()
            || matches!(self.name.as_str(), "." | "..")
            || self.name.contains('/')
        {
            return Err(io::Error::other("Invalid filename."));
        }
        let remote = format!("{}/{}", self.directory.trim_end_matches('/'), self.name);
        if let Some(server) = server {
            let mut cmd = client("scp", server);
            let host = host(server);
            if self.upload {
                scp(&mut cmd, &host, &remote, &self.local, true)?;
            } else {
                save(&self.local, |path| {
                    scp(&mut cmd, &host, &remote, path, false)
                })?;
            }
        } else {
            let file = Path::new(&self.directory).join(&self.name);
            let (from, to) = if self.upload {
                (&self.local, &file)
            } else {
                (&file, &self.local)
            };
            if fs::canonicalize(from).ok() == fs::canonicalize(to).ok() {
                return Err(io::Error::other(
                    "Choose a different source and destination.",
                ));
            }
            save(to, |path| fs::copy(from, path).map(|_| ()))?;
        }
        Ok(if self.upload {
            format!("Uploaded to {remote}")
        } else {
            format!("Saved to {}", self.local.display())
        })
    }
}

// A failed download must leave any existing destination intact.
fn save(destination: &Path, write: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::other("Select a destination file."))?;
    let temp = tempfile::NamedTempFile::new_in(parent)?.into_temp_path();
    write(&temp)?;
    temp.persist(destination).map_err(|e| e.error)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn failed_save_keeps_original() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let file = dir.path().join("keep me.txt");
        fs::write(&file, b"original")?;
        assert!(
            save(&file, |temp| {
                fs::write(temp, b"partial")?;
                Err(io::Error::other("interrupted"))
            })
            .is_err()
        );
        assert_eq!(fs::read(&file)?, b"original");
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn local_round_trip() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let source = dir.path().join("source.bin");
        let data = b"\x00\x01\xff";
        fs::write(&source, data)?;
        let mut job = Job {
            directory: dir.path().display().to_string(),
            name: "file.bin".into(),
            local: source,
            upload: true,
        };
        job.run(None)?;
        job.local = dir.path().join("download.bin");
        job.upload = false;
        job.run(None)?;
        assert_eq!(fs::read(job.local)?, data);
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires OpenSSH scp and local sftp-server"]
    fn scp_round_trip() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let input = dir.path().join("source file.bin");
        let output = dir.path().join("download file.bin");
        let data = b"\0sample\xff";
        fs::write(&input, data)?;
        let remote = format!(
            "/{}/remote file.bin",
            dir.path().display().to_string().replace('\\', "/")
        );
        let command = || {
            let mut cmd = Command::new("scp");
            cmd.args(["-D", "C:/Windows/System32/OpenSSH/sftp-server.exe"]);
            cmd
        };
        scp(&mut command(), "dummy", &remote, &input, true)?;
        save(&output, |temp| {
            scp(&mut command(), "dummy", &remote, temp, false)
        })?;
        assert_eq!(fs::read(&output)?, data);
        Ok(())
    }
}
