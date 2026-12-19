use crate::{Server, picker, transfer::Job};
use eframe::egui;
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
    sync::mpsc::{self, Receiver},
    thread,
};

struct Entry {
    name: String,
    folder: bool,
}

struct Listing {
    path: String,
    entries: Vec<Entry>,
}

fn local(path: &str) -> io::Result<Listing> {
    let path = Path::new(path);
    let entries = fs::read_dir(path)?
        .map(|item| {
            let item = item?;
            Ok(Entry {
                name: item.file_name().to_string_lossy().into_owned(),
                folder: item.file_type()?.is_dir(),
            })
        })
        .collect::<io::Result<_>>()?;
    Ok(Listing {
        path: path.display().to_string(),
        entries,
    })
}

fn remote(server: &Server, path: &str) -> io::Result<Listing> {
    let mut cmd = crate::transfer::client("sftp", server);
    cmd.args(["-b", "-", "--"])
        .arg(crate::transfer::host(server));
    sftp(&mut cmd, path)
}

fn sftp(cmd: &mut Command, path: &str) -> io::Result<Listing> {
    // Paths can originate in terminal output. Keep each argument on a single
    // batch line and never pass the path to a local or remote shell.
    if path.chars().any(char::is_control) {
        return Err(io::Error::other(
            "Unsupported control character in directory name.",
        ));
    }
    let quoted = path.replace('\\', "\\\\").replace('"', "\\\"");
    let mut child = cmd
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let written = writeln!(
        child.stdin.take().unwrap(),
        "@cd \"{quoted}\"\n@pwd\n@ls -lan"
    );
    let output = child.wait_with_output()?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        return Err(io::Error::other(format!(
            "SFTP failed. Check the directory, host key and SSH key or agent.\n{}",
            detail.trim()
        )));
    }
    written?;
    let text = String::from_utf8(output.stdout)
        .map_err(|_| io::Error::other("SFTP returned a non-UTF-8 filename."))?;
    parse_listing(&text)
}

fn parse_listing(text: &str) -> io::Result<Listing> {
    let mut lines = text.lines();
    let path = lines
        .next()
        .and_then(|line| line.strip_prefix("Remote working directory: "))
        .ok_or_else(|| io::Error::other("Unexpected SFTP working directory response."))?;
    let mut entries = Vec::new();
    for line in lines.filter(|line| !line.is_empty()) {
        // OpenSSH numeric long format: mode, links, uid, gid, size, month, day, time, name.
        let mut rest = line;
        for i in 0..8 {
            let (_, tail) = rest
                .split_once(' ')
                .ok_or_else(|| io::Error::other("Unexpected SFTP directory entry."))?;
            rest = if i == 7 { tail } else { tail.trim_start() };
        }
        if !matches!(rest, "." | ".." | "") && !rest.contains('/') {
            entries.push(Entry {
                name: rest.into(),
                folder: line.starts_with('d'),
            });
        }
    }
    Ok(Listing {
        path: path.into(),
        entries,
    })
}

fn prompt_path(line: &str, remote: bool) -> Option<String> {
    let line = line.trim_end();
    let path = if let Some(p) = line.strip_suffix('>') {
        let p = p.strip_prefix("PS ").unwrap_or(p);
        if p.contains('>')
            || !p.as_bytes().first()?.is_ascii_alphabetic()
            || !p[1..].starts_with(":\\")
        {
            return None;
        }
        if remote {
            format!("/{}", p.replace('\\', "/"))
        } else {
            p.into()
        }
    } else {
        let p = line.strip_suffix(['$', '#', '%'])?.trim_end();
        let p = p.split_once(':').map_or(p, |(_, tail)| tail);
        if p.starts_with('/') {
            p.into()
        } else if p == "~" || p.starts_with("~/") {
            let relative = p.strip_prefix("~/").unwrap_or("");
            if remote {
                if relative.is_empty() {
                    ".".into()
                } else {
                    format!("./{relative}")
                }
            } else {
                env::home_dir()?.join(relative).display().to_string()
            }
        } else {
            return None;
        }
    };
    if path.starts_with("//") || path.chars().any(char::is_control) {
        return None;
    }
    #[cfg(windows)]
    if !remote && (path.starts_with('/') || path.starts_with('\\')) {
        return None;
    }
    Some(path)
}

#[derive(Default)]
struct Transfers {
    confirm: Option<Job>,
    pending: Option<Receiver<io::Result<String>>>,
    message: Option<io::Result<String>>,
}

impl Transfers {
    fn start(&mut self, ctx: &egui::Context, server: Option<&Server>, job: Job) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.message = None;
        let ctx = ctx.clone();
        let server = server.cloned();
        thread::spawn(move || {
            let _ = tx.send(job.run(server.as_ref()));
            ctx.request_repaint();
        });
    }

    fn choose(
        &mut self,
        ctx: &egui::Context,
        server: Option<&Server>,
        list: &Listing,
        download: Option<&str>,
    ) -> io::Result<()> {
        let Some(local) = picker::choose(download)? else {
            return Ok(());
        };
        let name = match download {
            Some(name) => name.to_owned(),
            None => local
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(|| io::Error::other("Unsupported filename."))?
                .to_owned(),
        };
        let job = Job {
            directory: list.path.clone(),
            name,
            local,
            upload: download.is_none(),
        };
        if job.upload
            && let Some(existing) = list.entries.iter().find(|e| {
                e.name == job.name || (cfg!(windows) && e.name.eq_ignore_ascii_case(&job.name))
            })
        {
            if existing.folder {
                return Err(io::Error::other("A folder with this name already exists."));
            }
            self.confirm = Some(job);
        } else {
            self.start(ctx, server, job);
        }
        Ok(())
    }

    fn controls(
        &mut self,
        ui: &mut egui::Ui,
        server: Option<&Server>,
        list: &Listing,
        selected: Option<&str>,
    ) {
        if self.pending.is_some() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Transferring file…");
            });
            return;
        }
        if let Some(job) = &self.confirm {
            ui.label(format!("Replace {} in {}?", job.name, job.directory));
            ui.horizontal(|ui| {
                if ui.button("Replace").clicked() {
                    let job = self.confirm.take().unwrap();
                    self.start(ui.ctx(), server, job);
                }
                if ui.button("Cancel").clicked() {
                    self.confirm = None;
                }
            });
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let upload = ui
                .button("⏶ Upload")
                .on_hover_text("Choose a local file to copy here")
                .clicked();
            let download = ui
                .add_enabled(selected.is_some(), egui::Button::new("⏷ Download"))
                .on_disabled_hover_text("Select a file below first")
                .clicked();
            if upload || download {
                self.message = None;
                if let Err(e) =
                    self.choose(ui.ctx(), server, list, if upload { None } else { selected })
                {
                    self.message = Some(Err(e));
                }
            }
        });
        match &self.message {
            Some(Ok(text)) => {
                ui.weak(text);
            }
            Some(Err(err)) => {
                ui.colored_label(ui.visuals().error_fg_color, err.to_string());
            }
            None => {}
        }
    }
}

#[derive(Default)]
pub struct Directory {
    prompt: Option<String>,
    requested: Option<String>,
    pinned: bool,
    pending: Option<Receiver<io::Result<Listing>>>,
    result: Option<io::Result<Listing>>,
    selected: Option<String>,
    transfers: Transfers,
}

impl Directory {
    pub fn observe(
        &mut self,
        terminal: &egui_term::TerminalBackend,
        remote: bool,
        ctx: &egui::Context,
    ) {
        let grid = &terminal.last_content().grid;
        let cursor = grid.cursor.point;
        let line: String = grid
            .display_iter()
            .filter(|cell| cell.point.line == cursor.line && cell.point.column < cursor.column)
            .map(|cell| cell.cell.c)
            .collect();
        if let Some(path) = prompt_path(&line, remote)
            && self.prompt.as_ref() != Some(&path)
        {
            ctx.request_repaint();
            self.prompt = Some(path);
        }
    }

    fn request(&mut self, ctx: &egui::Context, server: Option<&Server>, path: String) {
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        self.requested = Some(path.clone());
        self.result = None;
        self.selected = None;
        self.transfers.confirm = None;
        let server = server.cloned();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let mut result = match server {
                Some(s) => remote(&s, &path),
                None => local(&path),
            };
            if let Ok(list) = &mut result {
                list.entries
                    .sort_by_cached_key(|e| (!e.folder, e.name.to_lowercase()));
            }
            let _ = tx.send(result);
            ctx.request_repaint();
        });
    }

    pub fn show(&mut self, ui: &mut egui::Ui, server: Option<&Server>) {
        let target = self.prompt.clone().unwrap_or_else(|| {
            if server.is_some() {
                ".".into()
            } else {
                crate::local_start_dir()
                    .unwrap_or_default()
                    .display()
                    .to_string()
            }
        });
        if let Some(rx) = &self.pending
            && let Ok(result) = rx.try_recv()
        {
            self.pending = None;
            self.result = Some(result);
        }
        if !self.pinned && self.pending.is_none() && self.requested.as_ref() != Some(&target) {
            self.request(ui.ctx(), server, target.clone());
        }
        let mut next = None;
        if let Some(rx) = &self.transfers.pending
            && let Ok(result) = rx.try_recv()
        {
            self.transfers.pending = None;
            if result.is_ok() && self.pending.is_none() {
                next = self.requested.clone();
            }
            self.transfers.message = Some(result);
        }
        ui.horizontal(|ui| {
            if ui
                .add_enabled(self.pending.is_none(), egui::Button::new("Refresh"))
                .clicked()
            {
                next = self.requested.clone();
            }
            if ui
                .add_enabled(self.pinned, egui::Button::new("Follow shell"))
                .clicked()
            {
                self.pinned = false;
                next = Some(target);
            }
        });
        if self.prompt.is_none() && !self.pinned {
            ui.weak("Waiting for a recognizable shell prompt. Showing the starting directory.");
        }
        ui.separator();
        match &self.result {
            None => {
                ui.spinner();
                ui.label("Reading directory…");
            }
            Some(Err(e)) => {
                ui.colored_label(ui.visuals().error_fg_color, e.to_string());
            }
            Some(Ok(list)) => {
                ui.monospace(&list.path);
                self.transfers
                    .controls(ui, server, list, self.selected.as_deref());
                let remote = server.is_some();
                let parent = if remote {
                    list.path
                        .trim_end_matches('/')
                        .rsplit_once('/')
                        .map(|(p, _)| {
                            if p.is_empty() {
                                "/".into()
                            } else {
                                p.to_string()
                            }
                        })
                } else {
                    Path::new(&list.path)
                        .parent()
                        .map(|p| p.display().to_string())
                };
                if let Some(parent) = parent
                    && ui.button("↑  Parent directory").clicked()
                {
                    self.pinned = true;
                    next = Some(parent);
                }
                if list.entries.is_empty() {
                    ui.weak("Empty directory");
                }
                egui::ScrollArea::vertical()
                    .id_salt(&list.path)
                    .show(ui, |ui| {
                        for entry in &list.entries {
                            if entry.folder {
                                if ui.button(format!("▸  {}", entry.name)).clicked() {
                                    self.pinned = true;
                                    next = Some(if remote {
                                        format!(
                                            "{}/{}",
                                            list.path.trim_end_matches('/'),
                                            entry.name
                                        )
                                    } else {
                                        Path::new(&list.path)
                                            .join(&entry.name)
                                            .display()
                                            .to_string()
                                    });
                                }
                            } else {
                                if ui
                                    .selectable_label(
                                        self.selected.as_ref() == Some(&entry.name),
                                        &entry.name,
                                    )
                                    .clicked()
                                {
                                    self.selected = Some(entry.name.clone());
                                }
                            }
                        }
                    });
            }
        }
        if let Some(path) = next {
            self.request(ui.ctx(), server, path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_symbols_render() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            ctx.fonts(|fonts| assert!(fonts.has_glyphs(&egui::FontId::proportional(14.0), "⏶⏷")));
        });
    }

    #[test]
    fn prompts() {
        assert_eq!(
            prompt_path(r"PS C:\Work Files> ", false).as_deref(),
            Some(r"C:\Work Files")
        );
        assert_eq!(
            prompt_path("me@host:~/repo$ ", true).as_deref(),
            Some("./repo")
        );
        assert_eq!(
            prompt_path("root@host:/opt/app# ", true).as_deref(),
            Some("/opt/app")
        );
        assert_eq!(prompt_path("host:~$ cd elsewhere", true), None);
        assert_eq!(prompt_path("Password: ", true), None);
    }

    #[test]
    fn local_listing() {
        let list = local(".").unwrap();
        assert!(list.entries.iter().any(|e| e.folder && e.name == "src"));
        assert!(
            list.entries
                .iter()
                .any(|e| !e.folder && e.name == "Cargo.toml")
        );
    }

    #[test]
    fn sftp_listing() {
        let list = parse_listing(
            "Remote working directory: /home/me\n\
drwxr-xr-x    2 1000     1000         4096 Dec 10 15:42 test folder\n\
-rw-------    1 1000     1000           20 Dec  1  2025 .hidden file\n",
        )
        .unwrap();
        assert_eq!(list.entries[0].name, "test folder");
        assert!(list.entries[0].folder);
        assert_eq!(list.entries[1].name, ".hidden file");
        assert!(!list.entries[1].folder);
        assert!(sftp(&mut Command::new("unused"), "bad\npath").is_err());
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires local OpenSSH sftp-server"]
    fn openssh_read_only() {
        let mut cmd = Command::new("sftp");
        cmd.args([
            "-D",
            "C:/Windows/System32/OpenSSH/sftp-server.exe",
            "-b",
            "-",
            "--",
            "dummy",
        ]);
        let list = sftp(&mut cmd, ".").unwrap();
        assert!(list.entries.iter().any(|e| e.folder && e.name == "src"));
        let files = sftp(&mut cmd, &format!("{}/src", list.path)).unwrap();
        assert!(
            files
                .entries
                .iter()
                .any(|e| !e.folder && e.name == "directory.rs")
        );
    }
}
