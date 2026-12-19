use egui_term::BackendSettings;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum X11Mode {
    Standard,
    Trusted,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Server {
    #[serde(default)]
    pub name: String,
    pub host: String,
    pub user: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x11: Option<X11Mode>,
    // No preference means auto-detect existing local WSL profiles.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wslg: Option<bool>,
}

impl Default for Server {
    fn default() -> Self {
        Self {
            name: String::new(),
            host: String::new(),
            user: String::new(),
            port: 22,
            identity: None,
            x11: None,
            wslg: None,
        }
    }
}

impl Server {
    pub fn title(&self) -> &str {
        if self.name.trim().is_empty() {
            &self.host
        } else {
            self.name.trim()
        }
    }

    pub fn label(&self, number: usize) -> String {
        format!("{number}: [{}], {}, {}", self.title(), self.host, self.user)
    }

    pub fn is_loopback(&self) -> bool {
        self.host.eq_ignore_ascii_case("localhost")
            || self
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|addr| addr.is_loopback())
    }

    pub fn uses_wslg(&self) -> bool {
        self.is_loopback()
            && self.wslg.unwrap_or_else(|| {
                cfg!(windows) && self.name.trim().eq_ignore_ascii_case("WSL") && self.x11.is_some()
            })
    }

    pub fn settings(&self) -> BackendSettings {
        if !self.uses_wslg() {
            return self.ssh_settings(self.x11);
        }
        // Start an interactive login shell on the WSL side. No setup text is
        // typed into the PTY, so this cannot interfere with authentication.
        let mut settings = self.ssh_settings(None);
        settings.args.insert(0, "-t".into());
        settings.args.push("exec env DISPLAY=:0 $SHELL -l".into());
        settings
    }

    fn ssh_settings(&self, forwarding: Option<X11Mode>) -> BackendSettings {
        let mut args = vec!["-o".into(), "BatchMode=no".into()];

        match forwarding {
            Some(X11Mode::Standard) => args.extend(["-X".into(), "-oForwardX11Trusted=no".into()]),
            Some(X11Mode::Trusted) => args.push("-Y".into()),
            None => args.push("-x".into()),
        }
        let mut env = std::collections::HashMap::new();
        if cfg!(windows)
            && forwarding.is_some()
            && std::env::var_os("DISPLAY").is_none_or(|v| v.is_empty())
        {
            env.insert("DISPLAY".into(), "localhost:0.0".into());
        }
        if let Some(key) = &self.identity {
            args.extend(["-i".into(), format!("~/.ssh/{key}")]);
        }
        args.extend(["-p".into(), self.port.to_string()]);
        args.extend([
            "-l".into(),
            self.user.clone(),
            "--".into(),
            self.host.clone(),
        ]);
        BackendSettings {
            shell: "ssh".into(),
            args,
            env,
            working_directory: None,
        }
    }
}

impl Server {
    pub fn registration(&self) -> io::Result<BackendSettings> {
        validate(std::slice::from_ref(self))?;
        let key = self
            .identity
            .as_ref()
            .ok_or_else(|| io::Error::other("Choose a public key."))?;
        let dir = std::env::home_dir()
            .ok_or_else(|| io::Error::other("No home directory."))?
            .join(".ssh");
        if !dir.join(key).is_file() {
            return Err(io::Error::other("Matching identity file not found."));
        }
        let path = dir.join(format!("{key}.pub"));
        let text = fs::read_to_string(&path)?;
        let script = install_command(&text)?;
        let mut check = std::process::Command::new("ssh-keygen");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            check.creation_flags(0x08000000);
        }
        if !check
            .args(["-l", "-f"])
            .arg(&path)
            .output()?
            .status
            .success()
        {
            return Err(io::Error::other(
                "OpenSSH could not validate the public key.",
            ));
        }
        let mut settings = self.ssh_settings(None);
        settings.args.insert(0, "-T".into());
        // The Windows PTY joins arguments verbatim; preserve the entire remote command.
        #[cfg(windows)]
        let script = format!("\"{script}\"");
        settings.args.push(script);
        Ok(settings)
    }
}

fn install_command(text: &str) -> io::Result<String> {
    // Never interpolate key comments, filenames or arbitrary file contents.
    let mut fields = text.split_whitespace();
    let kind = fields.next().unwrap_or_default();
    let blob = fields.next().unwrap_or_default();
    if text.trim().lines().count() != 1
        || !matches!(
            kind,
            "ssh-ed25519"
                | "ssh-rsa"
                | "ecdsa-sha2-nistp256"
                | "ecdsa-sha2-nistp384"
                | "ecdsa-sha2-nistp521"
                | "sk-ssh-ed25519@openssh.com"
                | "sk-ecdsa-sha2-nistp256@openssh.com"
        )
        || !(32..=16384).contains(&blob.len())
        || !blob
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    {
        return Err(io::Error::other(
            "Select a single OpenSSH public key (.pub).",
        ));
    }
    // Compare the key material even for entries with options. Never add an
    // unrestricted duplicate of a key that already has restrictions.
    Ok(format!(
        concat!(
            "set -e; umask 077; cd ~; ",
            "test ! -L .ssh; mkdir -p .ssh; cd .ssh; ",
            "test ! -L authorized_keys; ",
            "if test -e authorized_keys; then test -f authorized_keys; ",
            "if grep -Fq '{blob}' authorized_keys; then echo 'Key already present'; exit 0; ",
            "else test $? -eq 1; fi; fi; ",
            "printf '\\n%s\\n' '{kind} {blob}' >> authorized_keys; echo 'Public key installed'"
        ),
        kind = kind,
        blob = blob
    ))
}
fn valid_key_name(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with(['-', '.'])
        && key
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-_".contains(c))
}

pub fn key_names() -> Vec<String> {
    let Some(dir) = std::env::home_dir().map(|h| h.join(".ssh")) else {
        return vec![];
    };
    let mut keys: Vec<_> = fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let name = file.strip_suffix(".pub")?;
            (valid_key_name(name) && entry.path().is_file() && dir.join(name).is_file())
                .then(|| name.to_owned())
        })
        .collect();
    keys.sort();
    keys
}
pub fn list_path() -> io::Result<PathBuf> {
    Ok(std::env::home_dir()
        .ok_or_else(|| io::Error::other("Home directory unavailable"))?
        .join(".rusterm")
        .join("servers.json"))
}

fn validate(list: &[Server]) -> io::Result<()> {
    let invalid = |msg| io::Error::new(io::ErrorKind::InvalidInput, msg);
    for (i, s) in list.iter().enumerate() {
        if s.name.chars().any(char::is_control) {
            return Err(invalid("Alias cannot contain control characters."));
        }
        if !s.name.trim().is_empty()
            && list[..i]
                .iter()
                .any(|other| other.name.eq_ignore_ascii_case(&s.name))
        {
            return Err(invalid("Choose a unique server name."));
        }
        // The Windows PTY backend joins arguments into a command line.
        if s.host.is_empty()
            || s.host.starts_with('-')
            || !s
                .host
                .chars()
                .all(|c| c.is_alphanumeric() || ".-_:%".contains(c))
        {
            return Err(invalid(
                "Enter a hostname, SSH alias or IP address without a port.",
            ));
        }
        if s.user.is_empty()
            || s.user.starts_with('-')
            || !s
                .user
                .chars()
                .all(|c| c.is_alphanumeric() || ".-_@\\$".contains(c))
        {
            return Err(invalid("Enter a username without spaces or quotes."));
        }
        if let Some(key) = &s.identity
            && !valid_key_name(key)
        {
            return Err(invalid("Choose a key from your .ssh folder."));
        }
        if s.port == 0 {
            return Err(invalid("Port must be between 1 and 65535."));
        }
    }
    Ok(())
}

pub fn load(path: &Path) -> io::Result<Vec<Server>> {
    let data = match fs::read(path) {
        Ok(data) => data,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let list: Vec<Server> = serde_json::from_slice(&data)?;
    validate(&list)?;
    Ok(list)
}

pub fn save(path: &Path, list: &[Server]) -> io::Result<()> {
    validate(list)?;
    let data = serde_json::to_vec_pretty(list)?;
    fs::create_dir_all(path.parent().unwrap())?;
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, data)?;
    fs::rename(tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Server {
        Server {
            name: "Lab".into(),
            host: "lab.example".into(),
            user: "dev".into(),
            port: 2222,
            identity: None,
            x11: None,
            wslg: None,
        }
    }

    const TEST_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIMOCKMOCKMOCKMOCKMOCKMOCKMOCKMOCKMOCKMOCKMOCK";

    #[test]
    fn wslg_only_changes_the_local_interactive_shell() {
        let mut s = example();
        s.name = "WSL".into();
        s.host = "127.0.0.1".into();
        s.x11 = Some(X11Mode::Trusted);
        let legacy = serde_json::to_string(&s).unwrap();
        assert!(!legacy.contains("wslg"));
        let mut s: Server = serde_json::from_str(&legacy).unwrap();
        assert_eq!(s.uses_wslg(), cfg!(windows));
        s.wslg = Some(true);
        let settings = s.settings();
        assert!(settings.args.iter().any(|arg| arg == "-t"));
        assert!(settings.args.iter().any(|arg| arg == "-x"));
        assert_eq!(
            settings.args.last().unwrap(),
            "exec env DISPLAY=:0 $SHELL -l"
        );
        assert!(settings.env.is_empty());
        assert!(
            !s.ssh_settings(None)
                .args
                .iter()
                .any(|arg| arg.contains("DISPLAY"))
        );
        s.host = "example.org".into();
        assert!(!s.uses_wslg());
        assert!(s.settings().args.iter().any(|arg| arg == "-Y"));
        s.host = "localhost".into();
        s.wslg = Some(false);
        let saved = serde_json::to_string(&s).unwrap();
        assert!(!serde_json::from_str::<Server>(&saved).unwrap().uses_wslg());
    }
    #[test]
    fn forwarding_is_optional_and_per_server() {
        let mut s = example();
        let legacy = serde_json::to_string(&s).unwrap();
        assert!(!legacy.contains("x11"));
        assert!(
            serde_json::from_str::<Server>(&legacy)
                .unwrap()
                .x11
                .is_none()
        );
        for mode in [X11Mode::Standard, X11Mode::Trusted] {
            s.x11 = Some(mode);
            let json = serde_json::to_string(&s).unwrap();
            assert_eq!(serde_json::from_str::<Server>(&json).unwrap(), s);
            let settings = s.settings();
            assert!(
                settings
                    .args
                    .iter()
                    .any(|a| a == if mode == X11Mode::Trusted { "-Y" } else { "-X" })
            );
            if cfg!(windows) && std::env::var_os("DISPLAY").is_none() {
                assert_eq!(settings.env["DISPLAY"], "localhost:0.0");
            }
            let registration = s.ssh_settings(None);
            assert!(registration.env.is_empty());
            assert!(registration.args.iter().any(|a| a == "-x"));
        }
    }

    #[test]
    #[ignore = "requires OpenSSH"]
    fn openssh_x11_dry_run() {
        for (mode, forward, trusted) in [
            (None, "no", "no"),
            (Some(X11Mode::Standard), "yes", "no"),
            (Some(X11Mode::Trusted), "yes", "yes"),
        ] {
            let mut s = example();
            s.x11 = mode;
            let settings = s.settings();
            let output = std::process::Command::new(settings.shell)
                .args(["-G", "-F", "none"])
                .args(settings.args)
                .envs(settings.env)
                .output()
                .unwrap();
            assert!(output.status.success());
            let config = String::from_utf8_lossy(&output.stdout);
            assert!(config.lines().any(|l| l == format!("forwardx11 {forward}")));
            if mode.is_some() {
                assert!(
                    config
                        .lines()
                        .any(|l| l == format!("forwardx11trusted {trusted}"))
                );
            }
        }
    }
    #[test]
    #[ignore = "requires an existing OpenSSH key pair and ssh-keygen"]
    fn registration_dry_run() -> io::Result<()> {
        let mut s = example();
        s.host = "example.invalid".into();
        s.identity = key_names().into_iter().next();
        let settings = s.registration()?;
        let output = std::process::Command::new(settings.shell)
            .args(["-G", "-F", "none"])
            .args(&settings.args)
            .output()?;
        assert!(output.status.success());
        let config = String::from_utf8_lossy(&output.stdout);
        assert!(config.lines().any(|line| line == "user dev"));
        assert!(config.lines().any(|line| line == "port 2222"));
        assert!(config.lines().any(|line| line.starts_with("identityfile ")
            && line.ends_with(s.identity.as_deref().unwrap())));
        Ok(())
    }
    #[test]
    fn only_public_material_is_used() {
        let command = install_command(&format!("{TEST_KEY} untrusted; $(comment)")).unwrap();
        assert!(!command.contains("comment"));
        assert!(!command.contains('"'));
        assert!(install_command("-----BEGIN OPENSSH PRIVATE KEY-----").is_err());
        assert!(install_command(&format!("{TEST_KEY}\n{TEST_KEY}")).is_err());
        assert!(install_command(&format!("{TEST_KEY}';evil")).is_err());
    }

    #[test]
    fn key_selection_is_optional_and_persistent() {
        let mut s = example();
        let original = serde_json::to_string(&s).unwrap();
        assert!(!original.contains("identity"));
        assert_eq!(serde_json::from_str::<Server>(&original).unwrap(), s);
        s.identity = Some("id_ed25519".into());
        let saved = serde_json::to_string(&s).unwrap();
        assert_eq!(serde_json::from_str::<Server>(&saved).unwrap(), s);
        assert!(
            s.settings()
                .args
                .windows(2)
                .any(|p| p == ["-i", "~/.ssh/id_ed25519"])
        );
        s.identity = Some("../unsafe".into());
        assert!(validate(&[s]).is_err());
    }

    #[test]
    #[ignore = "requires a POSIX shell or Git for Windows"]
    fn install_preserves_existing_keys_and_restrictions() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!("rusterm-key-test-{}", std::process::id()));
        fs::create_dir(&root)?;
        let file = root.join(".ssh").join("authorized_keys");
        let script = install_command(TEST_KEY)?.replace("cd ~;", "cd .;");
        let run = || {
            let shell = if cfg!(windows) {
                r"C:\Program Files\Git\bin\bash.exe"
            } else {
                "sh"
            };
            let out = std::process::Command::new(shell)
                .current_dir(&root)
                .args(["-c", &script])
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
        };
        run();
        assert_eq!(fs::read_to_string(&file)?.trim(), TEST_KEY);
        fs::write(&file, "other key without trailing newline")?;
        run();
        run();
        assert_eq!(
            fs::read_to_string(&file)?,
            format!("other key without trailing newline\n{TEST_KEY}\n")
        );
        let restricted = format!("restrict {TEST_KEY} existing\n");
        fs::write(&file, &restricted)?;
        run();
        assert_eq!(fs::read_to_string(&file)?, restricted);
        fs::remove_file(file)?;
        fs::remove_dir(root.join(".ssh"))?;
        fs::remove_dir(root)
    }
    #[test]
    fn optional_alias_uses_host() {
        let mut server = example();
        assert_eq!(server.title(), "Lab");
        server.name.clear();
        server.host = "127.0.0.1".into();
        assert_eq!(server.title(), "127.0.0.1");
        let mut other = server.clone();
        other.user = "second".into();
        assert!(validate(&[server, other]).is_ok());
    }

    #[test]
    fn label_and_command() {
        let s = example();
        assert_eq!(s.label(1), "1: [Lab], lab.example, dev");
        assert_eq!(
            s.settings().args,
            [
                "-o",
                "BatchMode=no",
                "-x",
                "-p",
                "2222",
                "-l",
                "dev",
                "--",
                "lab.example"
            ]
        );
    }

    #[test]
    fn rejects_invalid_arguments_and_duplicate_names() {
        let mut s = example();
        assert!(validate(&[s.clone(), s.clone()]).is_err());
        for host in ["", "-V", "host arg", "user@example", "a\"b"] {
            s.host = host.into();
            assert!(validate(&[s.clone()]).is_err());
        }
        s.host = "2001:db8::1".into();
        assert!(validate(&[s]).is_ok());
    }

    #[test]
    fn save_edit_remove_and_reload() -> io::Result<()> {
        let path = std::env::temp_dir().join(format!("rusterm-test-{}.json", std::process::id()));
        assert!(load(&path)?.is_empty());
        let mut list = vec![example()];
        save(&path, &list)?;
        assert_eq!(load(&path)?, list);
        list[0].user = "ops".into();
        save(&path, &list)?;
        assert_eq!(load(&path)?, list);
        save(&path, &[])?;
        assert!(load(&path)?.is_empty());
        fs::write(&path, "invalid")?;
        assert!(load(&path).is_err());
        fs::remove_file(path)
    }
}
