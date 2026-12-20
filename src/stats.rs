use crate::{Session, transfer};
use eframe::egui;
use std::{
    io::{BufRead, BufReader, Read},
    process::{Child, Stdio},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};
use sysinfo::{Disks, Networks, System};

#[derive(Default)]
struct Stats {
    cpu: Option<f64>,
    ram: Option<String>,
    disks: Vec<String>,
    rates: Option<(f64, f64)>,
    uptime: u64,
}

fn capacity(used: u64, total: u64) -> Option<String> {
    if total == 0 {
        return None;
    }
    let mut used = used.min(total) as f64;
    let mut total = total as f64;
    let mut unit = "B";
    for next in ["KiB", "MiB", "GiB", "TiB", "PiB"] {
        if total < 1024. {
            break;
        }
        used /= 1024.;
        total /= 1024.;
        unit = next;
    }
    let short = |v: f64| format!("{v:.1}").trim_end_matches(".0").to_owned();
    Some(format!("{}/{} {unit}", short(used), short(total)))
}

fn local(tx: SyncSender<Stats>) {
    let mut system = System::new();
    let mut networks = Networks::new_with_refreshed_list();
    let mut disks = Disks::new();
    let mut last = Instant::now();
    let mut ready = false;
    loop {
        system.refresh_cpu_usage();
        system.refresh_memory();
        networks.refresh(true);
        let now = Instant::now();
        let elapsed = now.duration_since(last).as_secs_f64();
        last = now;
        let mut down = 0.;
        let mut up = 0.;
        for (name, net) in &networks {
            if name == "lo" || name.starts_with("Loopback") {
                continue;
            }
            down += net.received() as f64;
            up += net.transmitted() as f64;
        }
        disks.refresh(true);
        let partitions = disks
            .iter()
            .filter_map(|d| {
                let usage = capacity(
                    d.total_space().saturating_sub(d.available_space()),
                    d.total_space(),
                )?;
                Some(format!("{} {usage}", d.mount_point().display()))
            })
            .collect();
        let sample = Stats {
            cpu: ready.then(|| system.global_cpu_usage() as f64),
            ram: capacity(system.used_memory(), system.total_memory()),
            disks: partitions,
            rates: ready.then(|| (down / elapsed, up / elapsed)),
            uptime: System::uptime(),
        };
        if tx.send(sample).is_err() {
            break;
        }
        ready = true;
        thread::sleep(Duration::from_secs(2));
    }
}

// One read-only OpenSSH stream, independent of the interactive PTY.
const LINUX: &str = r#"export LC_ALL=C
test -r /proc/stat && test -r /proc/net/dev || exit 1
while :; do
  df -Pk | awk 'NR>1 && $1 !~ /^(tmpfs|devtmpfs|shm|ramfs|none|\/dev\/loop[0-9]+)$/ && $2>0 {
    used=$3; size=$2
    sub(/^.*[[:space:]][0-9]+%[[:space:]]+/, "")
    print "D", used, size, $0
  }'
  awk '
    $1=="cpu" {for(i=2;i<=9;i++) total+=$i; idle=$5+$6}
    $1=="MemTotal:" {mem=$2}
    $1=="MemAvailable:" {avail=$2}
    FILENAME=="/proc/net/dev" && $1 ~ /:$/ && $1!="lo:" {rx+=$2; tx+=$10}
    FILENAME=="/proc/uptime" {uptime=$1}
    END {printf "%.0f %.0f %.0f %.0f %.0f %.0f %.2f\n",total,idle,mem,avail,rx,tx,uptime}
  ' /proc/stat /proc/meminfo /proc/net/dev /proc/uptime || exit
  sleep 2 || exit
done"#;

fn partition(line: &str) -> Option<String> {
    let mut parts = line.trim_end().strip_prefix("D ")?.splitn(3, ' ');
    let used = parts.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let total = parts.next()?.parse::<u64>().ok()?.checked_mul(1024)?;
    let path = parts.next()?;
    Some(format!("{path} {}", capacity(used, total)?))
}

fn remote_sample(line: &str, previous: &mut Option<[f64; 7]>) -> Option<Stats> {
    let values: [f64; 7] = line
        .split_whitespace()
        .map(str::parse)
        .collect::<Result<Vec<_>, _>>()
        .ok()?
        .try_into()
        .ok()?;
    if values.iter().any(|v| !v.is_finite() || *v < 0.) {
        return None;
    }
    let [total, idle, mem, avail, rx, tx, time] = values;
    let mut sample = Stats {
        ram: capacity(((mem - avail) * 1024.) as u64, (mem * 1024.) as u64),
        uptime: time as u64,
        ..Default::default()
    };
    if let Some(old) = previous.replace(values) {
        let ticks = total - old[0];
        if ticks > 0. {
            sample.cpu = Some((100. * (1. - (idle - old[1]) / ticks)).clamp(0., 100.));
        }
        let dt = time - old[6];
        if dt > 0. && rx >= old[4] && tx >= old[5] {
            sample.rates = Some(((rx - old[4]) / dt, (tx - old[5]) / dt));
        }
    }
    Some(sample)
}

pub(super) struct Monitor {
    id: u64,
    child: Option<Child>,
    samples: Receiver<Stats>,
    latest: Option<Stats>,
    updated: Instant,
    scroll: BarScroll,
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }
}

impl Monitor {
    fn start(session: &Session) -> Self {
        let (tx, samples) = mpsc::sync_channel(1);
        let mut monitor = Self {
            id: session.id,
            child: None,
            samples,
            latest: None,
            updated: Instant::now(),
            scroll: BarScroll::default(),
        };
        if let Some(server) = &session.server {
            let mut cmd = transfer::client("ssh", server);
            if let Ok(mut child) = cmd
                .args([
                    "-T",
                    "-x",
                    "-oClearAllForwardings=yes",
                    "--",
                    &server.host,
                    LINUX,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
            {
                let output = child.stdout.take().unwrap();
                monitor.child = Some(child);
                thread::spawn(move || {
                    let mut previous = None;
                    let mut disks = Vec::new();
                    let mut reader = BufReader::new(output);
                    loop {
                        let mut line = String::new();
                        if !matches!(
                            reader.by_ref().take(8192).read_line(&mut line),
                            Ok(1..=8191)
                        ) {
                            break;
                        }
                        if let Some(entry) = partition(&line) {
                            if disks.len() < 4096 {
                                disks.push(entry);
                            }
                        } else if let Some(mut sample) = remote_sample(&line, &mut previous) {
                            sample.disks = std::mem::take(&mut disks);
                            if tx.send(sample).is_err() {
                                break;
                            }
                        }
                    }
                });
            }
        } else {
            thread::spawn(move || local(tx));
        }
        monitor
    }
}

fn rate(mut n: f64) -> String {
    for unit in ["B", "KiB", "MiB", "GiB"] {
        if n < 1024. || unit == "GiB" {
            return format!("{n:.0} {unit}/s");
        }
        n /= 1024.;
    }
    unreachable!()
}

fn uptime(seconds: u64) -> String {
    let days = seconds / 86400;
    let clock = format!("{:02}:{:02}", seconds / 3600 % 24, seconds / 60 % 60);
    if days == 0 {
        clock
    } else {
        format!("{days}d {clock}")
    }
}

// The last two words are the capacity and unit, even for paths with spaces.
fn disk_slot(entry: &str) -> String {
    let mut parts = entry.rsplitn(3, ' ');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(unit), Some(amount), Some(path)) => format!("{path} {amount:>13} {unit:<3}"),
        _ => entry.to_owned(),
    }
}

pub(super) fn show(ctx: &egui::Context, state: &mut Option<Monitor>, session: Option<&Session>) {
    let Some(session) = session else {
        *state = None;
        return;
    };
    if state.as_ref().is_none_or(|m| m.id != session.id) {
        *state = Some(Monitor::start(session));
    }
    let monitor = state.as_mut().unwrap();
    ctx.request_repaint_after(Duration::from_secs(1));
    if let Ok(sample) = monitor.samples.try_recv() {
        monitor.latest = Some(sample);
        monitor.updated = Instant::now();
    }
    let failed = monitor.updated.elapsed() > Duration::from_secs(12)
        || monitor
            .child
            .as_mut()
            .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))));
    let mut retry = false;
    egui::TopBottomPanel::bottom("system_stats")
        .exact_height(24.)
        .show(ctx, |ui| {
            ui.horizontal_centered(|ui| {
                if failed {
                    ui.small("Stats unavailable").on_hover_text(
                        "Linux hosts need a trusted key and passwordless SSH access.",
                    );
                    if ui.small_button("Retry").clicked() {
                        retry = true;
                    }
                    return;
                }
                let Some(s) = &monitor.latest else {
                    ui.small("Reading system stats…");
                    return;
                };
                scrolling_row(ui, &mut monitor.scroll, |ui| metrics(ui, s));
            });
        });
    if retry {
        *state = None;
    }
}

#[derive(Default)]
struct BarScroll {
    offset: f32,
    width: f32,
}

fn scrolling_row(ui: &mut egui::Ui, scroll: &mut BarScroll, contents: impl FnOnce(&mut egui::Ui)) {
    let bounds = ui.available_rect_before_wrap();
    let viewport = bounds.shrink2(egui::vec2(26., 0.));
    let limit = (scroll.width - viewport.width()).max(0.);
    scroll.offset = scroll.offset.min(limit);
    for (x, icon, hint, direction, enabled) in [
        (
            bounds.left() + 11.,
            "‹",
            "Scroll stats left",
            -1.,
            scroll.offset > 0.,
        ),
        (
            bounds.right() - 11.,
            "›",
            "Scroll stats right",
            1.,
            scroll.offset < limit,
        ),
    ] {
        let rect =
            egui::Rect::from_center_size(egui::pos2(x, bounds.center().y), egui::vec2(22., 20.));
        let mut button = ui.new_child(egui::UiBuilder::new().max_rect(rect));
        if button
            .add_enabled(
                enabled,
                egui::Button::new(egui::RichText::new(icon).size(17.))
                    .min_size(rect.size())
                    .frame(false),
            )
            .on_hover_text(hint)
            .clicked()
        {
            ui.ctx().request_repaint();
            scroll.offset =
                (scroll.offset + direction * (viewport.width() * 0.75).min(280.)).clamp(0., limit);
        }
    }
    // Keep the controls outside the clip area, even at the end of a long mount list.
    let mut row = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(viewport.translate(egui::vec2(-scroll.offset, 0.)))
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    row.set_clip_rect(viewport.intersect(ui.clip_rect()));
    row.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
    contents(&mut row);
    let width = row.min_rect().width();
    if scroll.width != width {
        scroll.width = width;
        ui.ctx().request_repaint();
    }
}

fn metrics(ui: &mut egui::Ui, s: &Stats) {
    // Reserve character slots even before the first CPU/network delta arrives.
    let compact = ui.available_width() < 820.;
    let size = if compact { 10.5 } else { 12. };
    let font = egui::FontId::monospace(size);
    let digit = ui.fonts(|f| f.glyph_width(&font, '0'));
    ui.spacing_mut().item_spacing.x = if compact { 3. } else { 7. };
    let cell = |ui: &mut egui::Ui, value: String, chars: usize, hint: &str| {
        let (rect, response) = ui.allocate_exact_size(
            egui::vec2((chars as f32 * digit).ceil() + 2., ui.available_height()),
            egui::Sense::hover(),
        );
        ui.painter().with_clip_rect(rect).text(
            rect.right_center(),
            egui::Align2::RIGHT_CENTER,
            &value,
            font.clone(),
            ui.visuals().text_color(),
        );
        response.on_hover_text(format!("{hint}  {value}"));
    };
    let label = |ui: &mut egui::Ui, name: &str| {
        ui.weak(egui::RichText::new(name).size(size));
    };
    label(ui, "CPU");
    cell(
        ui,
        s.cpu.map_or_else(|| "–".into(), |n| format!("{n:.0}%")),
        4,
        "Average across all processors",
    );
    ui.separator();
    label(ui, "RAM");
    cell(
        ui,
        s.ram.clone().unwrap_or_else(|| "–".into()),
        17,
        "Physical memory used",
    );
    ui.separator();
    label(ui, "Net");
    for (arrow, speed, hint) in [
        ("⏷", s.rates.map(|r| r.0), "Download"),
        ("⏶", s.rates.map(|r| r.1), "Upload"),
    ] {
        label(ui, arrow);
        cell(ui, speed.map_or_else(|| "–".into(), rate), 10, hint);
    }
    ui.separator();
    label(ui, "Up");
    cell(
        ui,
        uptime(s.uptime),
        11,
        "Time since boot in days, hours and minutes",
    );
    ui.separator();
    label(ui, "Disk");
    if s.disks.is_empty() {
        ui.small("–");
    } else {
        let summary = s
            .disks
            .iter()
            .map(|entry| disk_slot(entry))
            .collect::<Vec<_>>()
            .join("  ·  ");
        ui.add(egui::Label::new(egui::RichText::new(summary).monospace().size(size)).extend())
            .on_hover_text(s.disks.join("\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scroll_status_bar() {
        let ctx = egui::Context::default();
        let mut scroll = BarScroll::default();
        let stats = Stats {
            disks: (0..8).map(|n| format!("/data{n} 100/200 GiB")).collect(),
            ..Default::default()
        };
        let mut frame = |width, click: Option<bool>| {
            let mut input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(width, 400.),
                )),
                ..Default::default()
            };
            if let Some(right) = click {
                let pos = egui::pos2(if right { width - 19. } else { 19. }, 388.);
                input.events.push(egui::Event::PointerMoved(pos));
                for pressed in [true, false] {
                    input.events.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: Default::default(),
                    });
                }
            }
            let _ = ctx.run(input, |ctx| {
                egui::TopBottomPanel::bottom("test")
                    .exact_height(24.)
                    .show(ctx, |ui| {
                        ui.horizontal_centered(|ui| {
                            scrolling_row(ui, &mut scroll, |ui| metrics(ui, &stats))
                        });
                    });
            });
            scroll.offset
        };
        frame(680., None);
        frame(680., None);
        assert!(frame(680., Some(true)) > 0.);
        frame(680., None);
        assert_eq!(frame(680., Some(false)), 0.);
        frame(680., None);
        assert!(frame(680., Some(true)) > 0.);
        assert_eq!(frame(3200., None), 0.);
    }
    #[test]
    #[ignore = "samples live host counters"]
    fn local_counters() {
        let (tx, rx) = mpsc::sync_channel(1);
        thread::spawn(move || local(tx));
        for ready in [false, true] {
            let s = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(s.ram.is_some() && !s.disks.is_empty());
            assert_eq!(s.cpu.is_some(), ready);
            assert_eq!(s.rates.is_some(), ready);
        }
    }
    #[test]
    fn disk_slots_keep_following_partitions_aligned() {
        let low = disk_slot("/mnt/My Data 9/512 GiB");
        let high = disk_slot("/mnt/My Data 100.5/512 GiB");
        assert_eq!(low.len(), high.len());
        assert_eq!(low.find("/512"), high.find("/512"));
        assert!(low.starts_with("/mnt/My Data "));
    }
    #[test]
    fn capacity_units() {
        assert_eq!(capacity(0, 0), None);
        assert_eq!(capacity(15 << 29, 16 << 30).as_deref(), Some("7.5/16 GiB"));
    }
    #[test]
    fn linux_deltas() {
        let mut prev = None;
        assert!(remote_sample("banner", &mut prev).is_none());
        let first = remote_sample("100 40 800 200 100 200 10", &mut prev).unwrap();
        assert!(first.cpu.is_none() && first.rates.is_none());
        let next = remote_sample("200 65 800 200 300 600 12", &mut prev).unwrap();
        assert_eq!(next.cpu, Some(75.));
        assert_eq!(next.ram.as_deref(), Some("600/800 KiB"));
        assert_eq!(partition("D 55 100 /").as_deref(), Some("/ 55/100 KiB"));
        assert_eq!(
            partition("D 10 20 /mnt/My Data\n").as_deref(),
            Some("/mnt/My Data 10/20 KiB")
        );
        assert_eq!(next.rates, Some((100., 200.)));
        assert_eq!(uptime(90120), "1d 01:02");
        assert_eq!(rate(2048.), "2 KiB/s");
    }
}
