    use std::env;
use std::fs;
use std::process::Command;
use std::thread;
use std::time::Duration;
use clap::{Parser, ValueEnum};
use log::{debug, info, warn, LevelFilter};

/// Logical length of a panel's short side, used for the layout until the compositor reports one.
const DEFAULT_PANEL_SIDE: i32 = 900;

#[derive(Parser, Debug)]
#[command(name = "yoga-screens", about = "Apply display settings based on yoga mode")]
struct Args {
    #[arg(long, help = "Use given mode instead of querying yoga-book-modes")]
    mode: Option<String>,

    #[arg(long, default_value_t = 500, help = "Poll interval ms")]
    poll_ms: u64,

    #[arg(long, default_value_t = 0, help = "Number of polls/updates (0 forever)")]
    repeat: u32,

    #[arg(long, action, help = "Equivalent to --repeat 1")]
    once: bool,

    #[arg(long, action, help = "Do not execute compositor commands, only print actions")]
    dry_run: bool,

    #[arg(long, value_enum, default_value_t = Backend::Auto, help = "Compositor to configure; auto detects it from the session")]
    backend: Backend,

    #[arg(long, default_value = "info", help = "info|debug")]
    log_level: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Backend {
    Auto,
    /// `niri msg`
    Niri,
    /// KDE Plasma (KWin), through `kscreen-doctor`
    Kde,
}

impl Backend {
    fn detect() -> Backend {
        // XDG_CURRENT_DESKTOP first: the systemd user environment can keep a stale NIRI_SOCKET
        // from an earlier niri session.
        let desktop = env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().to_lowercase();
        if desktop.split(':').any(|d| d == "kde") {
            Backend::Kde
        } else if desktop.split(':').any(|d| d == "niri") || env::var_os("NIRI_SOCKET").is_some() {
            Backend::Niri
        } else if env::var_os("KDE_FULL_SESSION").is_some() {
            Backend::Kde
        } else {
            Backend::Niri
        }
    }
}

#[derive(Debug, Clone)]
struct DisplayState {
    on: bool,
    transform: String,
    logical_position: (i32, i32),
    logical_size: (i32, i32),
}

impl Default for DisplayState {
    fn default() -> Self {
        DisplayState { on: false, transform: "normal".to_string(), logical_position: (0, 0), logical_size: (0, 0) }
    }
}

/// One output setting to apply; transforms use niri's names (normal, 90, 180, 270).
#[derive(Debug, Clone)]
enum Change {
    Power(&'static str, bool),
    Transform(&'static str, String),
    Position(&'static str, (i32, i32)),
}

fn read_outputs(backend: Backend) -> (DisplayState, DisplayState) {
    match backend {
        Backend::Kde => read_kde_outputs(),
        _ => read_niri_outputs(),
    }
}

fn read_niri_outputs() -> (DisplayState, DisplayState) {
    let output = Command::new("niri").arg("msg").arg("outputs").output().ok();
    let stdout = output.as_ref().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();

    let mut edp1 = DisplayState::default();
    let mut edp2 = edp1.clone();

    let mut current_output: Option<String> = None;

    for line in stdout.lines() {
        let line = line.trim();
        if line.starts_with("Output ") {
            if line.contains("(eDP-1)") {
                current_output = Some("eDP-1".to_string());
                edp1.on = true;
            } else if line.contains("(eDP-2)") {
                current_output = Some("eDP-2".to_string());
                edp2.on = true;
            } else {
                current_output = None;
            }
            continue;
        }

        if let Some(ref curr) = current_output {
            let state = if curr == "eDP-1" { &mut edp1 } else { &mut edp2 };
            if line.contains("disabled") || line.contains("enabled: false") || line.contains("Current mode: disabled") {
                state.on = false;
            } else if let Some(pos) = parse_logical_position(line) {
                state.logical_position = pos;
            } else if let Some(size) = parse_logical_size(line) {
                state.logical_size = size;
            } else if let Some(t) = parse_transform(line) {
                state.transform = t;
            }
        }
    }

    (edp1, edp2)
}

/// Reads `kscreen-doctor -j`. KWin's rotation includes the panel's mounting orientation, which
/// niri hides, so it's taken back out to keep transforms in niri's terms.
fn read_kde_outputs() -> (DisplayState, DisplayState) {
    let output = Command::new("kscreen-doctor").arg("-j").output().ok();
    let json: serde_json::Value = output
        .and_then(|o| serde_json::from_slice(&o.stdout).ok())
        .unwrap_or_default();

    let mut edp1 = DisplayState::default();
    let mut edp2 = edp1.clone();

    for out in json["outputs"].as_array().into_iter().flatten() {
        let name = out["name"].as_str().unwrap_or_default();
        let state = match name {
            "eDP-1" => &mut edp1,
            "eDP-2" => &mut edp2,
            _ => continue,
        };
        state.on = out["enabled"].as_bool().unwrap_or(false);
        state.logical_position = (
            out["pos"]["x"].as_i64().unwrap_or(0) as i32,
            out["pos"]["y"].as_i64().unwrap_or(0) as i32,
        );
        let rotation = out["rotation"].as_u64().and_then(kde_rotation_degrees).unwrap_or(0);
        state.transform = degrees_to_transform((rotation + 360 - panel_orientation(name)) % 360);

        let scale = out["scale"].as_f64().filter(|s| *s > 0.0).unwrap_or(1.0);
        let (w, h) = (
            (out["size"]["width"].as_f64().unwrap_or(0.0) / scale).round() as i32,
            (out["size"]["height"].as_f64().unwrap_or(0.0) / scale).round() as i32,
        );
        state.logical_size = if rotation % 180 == 90 { (h, w) } else { (w, h) };
    }

    (edp1, edp2)
}

/// KScreen's rotation flags (1 none, 2 left, 4 inverted, 8 right) as counter-clockwise degrees.
fn kde_rotation_degrees(rotation: u64) -> Option<u32> {
    match rotation {
        1 => Some(0),
        2 => Some(90),
        4 => Some(180),
        8 => Some(270),
        _ => None,
    }
}

fn kde_rotation_name(degrees: u32) -> &'static str {
    match degrees % 360 {
        90 => "left",
        180 => "inverted",
        270 => "right",
        _ => "none",
    }
}

fn transform_degrees(transform: &str) -> Option<u32> {
    match transform {
        "normal" => Some(0),
        "90" => Some(90),
        "180" => Some(180),
        "270" => Some(270),
        _ => None,
    }
}

fn degrees_to_transform(degrees: u32) -> String {
    match degrees % 360 {
        90 => "90",
        180 => "180",
        270 => "270",
        _ => "normal",
    }
    .to_string()
}

/// Rotation (counter-clockwise degrees) of a panel mounted at an angle, as forced on the kernel
/// command line with `video=<connector>:panel_orientation=...`. KWin includes it in an output's
/// rotation, the same way it does for orientations from the kernel's built-in quirks.
fn panel_orientation(connector: &str) -> u32 {
    let cmdline = fs::read_to_string("/proc/cmdline").unwrap_or_default();
    let prefix = format!("video={}:", connector);
    cmdline
        .split_whitespace()
        .filter_map(|arg| arg.strip_prefix(&prefix))
        .flat_map(|opts| opts.split(','))
        .filter_map(|opt| opt.strip_prefix("panel_orientation="))
        .map(|orientation| match orientation {
            "upside_down" => 180,
            "left_side_up" => 90,
            "right_side_up" => 270,
            _ => 0,
        })
        .last()
        .unwrap_or(0)
}

fn parse_logical_position(line: &str) -> Option<(i32, i32)> {
    if line.starts_with("Logical position:") {
        let parts: Vec<&str> = line.split_once(':')?.1.split(',').collect();
        if parts.len() == 2 {
            return Some((parts[0].trim().parse().ok()?, parts[1].trim().parse().ok()?));
        }
    }
    None
}

fn parse_logical_size(line: &str) -> Option<(i32, i32)> {
    if line.starts_with("Logical size:") {
        let parts: Vec<&str> = line.split_once(':')?.1.split('x').collect();
        if parts.len() == 2 {
            return Some((parts[0].trim().parse().ok()?, parts[1].trim().parse().ok()?));
        }
    }
    None
}

fn parse_transform(line: &str) -> Option<String> {
    if line.starts_with("Transform:") {
        let t = line.split_once(':')?.1.trim();
        return match t {
            "normal" | "0" => Some("normal".to_string()),
            "inverted" | "180" => Some("180".to_string()),
            "90" => Some("90".to_string()),
            "270" => Some("270".to_string()),
            _ => Some("normal".to_string()),
        };
    }
    None
}

/// Logical length of the panels' short side (both panels are the same), which is how far the
/// layout offsets one display from the other.
fn panel_side(edp1: &DisplayState, edp2: &DisplayState) -> i32 {
    [edp1, edp2]
        .into_iter()
        .filter(|d| d.on)
        .map(|d| d.logical_size.0.min(d.logical_size.1))
        .find(|&side| side > 0)
        .unwrap_or(DEFAULT_PANEL_SIDE)
}

fn map_orientation_to_transform(orient: &str) -> String {
    match orient.to_lowercase().as_str() {
        "normal" | "top-up" | "up" => "normal".to_string(),
        "leftup" | "left-up" | "left" => "90".to_string(),
        "rightup" | "right-up" | "right" => "270".to_string(),
        "bottomup" | "bottom-up" | "bottom" | "inverted" => "180".to_string(),
        _ => "__".to_string(),  // Placeholder
    }
}

fn mode_transform(mode: &str) -> (String, String, bool, bool) {
    let (mut top_t, mut bottom_t, top_on, mut bottom_on) = ("__".to_string(), "__".to_string(), true, true);

    match mode.to_lowercase().as_str() {
        m if m.starts_with("tablet:canvas") => {
            top_t = "normal".to_string();
            bottom_t = "normal".to_string();
            bottom_on = false;
        }
        m if m.starts_with("tablet:flat") => {
            let orient = m.strip_prefix("tablet:flat:").unwrap_or("normal");
            top_t = map_orientation_to_transform(orient);
            bottom_t = "normal".to_string();
            bottom_on = false;
        }
        m if m.starts_with("tent") => {
            top_t = "180".to_string();
            bottom_t = "normal".to_string();
        }
        m if m.starts_with("stand") => {
            top_t = "normal".to_string();
            bottom_t = "normal".to_string();
            bottom_on = false;
        }
        m if m.starts_with("book:left") => {
            top_t = "90".to_string();
            bottom_t = "90".to_string();
        }
        m if m.starts_with("book:right") => {
            top_t = "270".to_string();
            bottom_t = "270".to_string();
        }
        m if m.starts_with("laptop:closed") => {
            top_t = "normal".to_string();
            bottom_t = "normal".to_string();
            bottom_on = false;
        }
        m if m.starts_with("laptop") => {
            top_t = "normal".to_string();
            bottom_t = "normal".to_string();
        }
        _ => {}
    }

    (top_t, bottom_t, top_on, bottom_on)
}

fn set_display_plan(mode: &str, side: i32) -> (bool, bool, String, String, i32, i32, i32, i32) {
    let (mut top_t, mut bottom_t, top_on, bottom_on) = mode_transform(mode);
    if top_t == "__" { top_t = String::new(); }
    if bottom_t == "__" { bottom_t = String::new(); }

    let (mut top_x, mut top_y, mut bottom_x, mut bottom_y) = (0, 0, 0, side);
    if mode.to_lowercase().contains("book:right") {
        bottom_x = side;
        bottom_y = 0;
    } else if mode.to_lowercase().contains("book:left") {
        top_x = side;
        top_y = 0;
        bottom_x = 0;
        bottom_y = 0;
    }

    (top_on, bottom_on, top_t, bottom_t, top_x, top_y, bottom_x, bottom_y)
}

fn apply_changes(backend: Backend, changes: &[Change], dry_run: bool) {
    let changes: Vec<&Change> = changes
        .iter()
        .filter(|change| match change {
            Change::Transform(display, t) if transform_degrees(t).is_none() => {
                info!("Skipping invalid transform '{}' for {}", t, display);
                false
            }
            _ => true,
        })
        .collect();
    if changes.is_empty() {
        return;
    }
    match backend {
        Backend::Kde => apply_kde(&changes, dry_run),
        _ => changes.into_iter().for_each(|change| apply_niri(change, dry_run)),
    }
}

fn apply_niri(change: &Change, dry_run: bool) {
    let args = match change {
        Change::Power(display, on) => vec![display.to_string(), if *on { "on" } else { "off" }.to_string()],
        Change::Transform(display, t) => vec![display.to_string(), "transform".to_string(), t.clone()],
        Change::Position(display, (x, y)) => {
            vec![display.to_string(), "position".to_string(), "set".to_string(), x.to_string(), y.to_string()]
        }
    };
    if dry_run {
        info!("Would run: niri msg output {}", args.join(" "));
    } else {
        Command::new("niri").args(["msg", "output"]).args(&args).output().ok();
    }
}

/// Applies everything in one `kscreen-doctor` call, so KWin switches layouts in one step instead
/// of passing through (and possibly rejecting) intermediate ones.
fn apply_kde(changes: &[&Change], dry_run: bool) {
    let args: Vec<String> = changes
        .iter()
        .map(|change| match change {
            Change::Power(display, on) => format!("output.{}.{}", display, if *on { "enable" } else { "disable" }),
            Change::Transform(display, t) => {
                let degrees = transform_degrees(t).unwrap_or(0) + panel_orientation(display);
                format!("output.{}.rotation.{}", display, kde_rotation_name(degrees))
            }
            Change::Position(display, (x, y)) => format!("output.{}.position.{},{}", display, x, y),
        })
        .collect();
    if dry_run {
        info!("Would run: kscreen-doctor {}", args.join(" "));
        return;
    }
    match Command::new("kscreen-doctor").args(&args).output() {
        Ok(out) if !out.status.success() => {
            warn!("kscreen-doctor {} failed: {}", args.join(" "), String::from_utf8_lossy(&out.stderr).trim());
        }
        Err(err) => warn!("couldn't run kscreen-doctor: {}", err),
        Ok(_) => {}
    }
}

fn main() {
    let mut args = Args::parse();
    if args.once {
        args.repeat = 1;
    }

    env_logger::builder().filter_level(if args.log_level == "debug" { LevelFilter::Debug } else { LevelFilter::Info }).init();

    let backend = if args.backend == Backend::Auto { Backend::detect() } else { args.backend };
    info!("backend={:?}", backend);

    let mut prev_mode = String::new();
    let mut repeat = args.repeat;

    loop {
        let mode = if let Some(m) = &args.mode {
            m.clone()
        } else {
            let current = yoga_book_modes::get_current_mode(0, 1, false, &prev_mode);  // No sticky for this app, per script
            if current == "Unknown" {
                debug!("mode=Unknown; keeping previous mode={}", prev_mode);
                prev_mode.clone()
            } else {
                current
            }
        };

        if mode == prev_mode {
            debug!("mode unchanged ({}); skipping display commands", mode);
        } else {
            // Only read on changes: kscreen-doctor is too heavy to run on every poll.
            let (edp1, edp2) = read_outputs(backend);
            debug!("read_outputs: top_on={} bottom_on={} top_transform={} bottom_transform={} top_pos={:?} bottom_pos={:?}",
                edp1.on, edp2.on, edp1.transform, edp2.transform, edp1.logical_position, edp2.logical_position);

            let (want_top_on, want_bottom_on, want_top_t, want_bottom_t, want_top_x, want_top_y, want_bottom_x, want_bottom_y) =
                set_display_plan(&mode, panel_side(&edp1, &edp2));
            let mut changes = Vec::new();

            // Force eDP-2 off in Stand/Tablet
            if mode == "Stand" || mode.starts_with("Tablet:") {
                changes.push(Change::Power("eDP-2", false));
            }

            // Apply top (eDP-1)
            if edp1.on != want_top_on {
                changes.push(Change::Power("eDP-1", want_top_on));
            }
            if want_top_on {
                if !want_top_t.is_empty() {
                    changes.push(Change::Transform("eDP-1", want_top_t.clone()));
                }
                if edp1.logical_position != (want_top_x, want_top_y) {
                    changes.push(Change::Position("eDP-1", (want_top_x, want_top_y)));
                }
            }

            // Apply bottom (eDP-2)
            if edp2.on != want_bottom_on && !(mode == "Stand" || mode.starts_with("Tablet:")) {
                changes.push(Change::Power("eDP-2", want_bottom_on));
            }
            if want_bottom_on {
                if !want_bottom_t.is_empty() {
                    changes.push(Change::Transform("eDP-2", want_bottom_t.clone()));
                }
                if edp2.logical_position != (want_bottom_x, want_bottom_y) {
                    changes.push(Change::Position("eDP-2", (want_bottom_x, want_bottom_y)));
                }
            }

            apply_changes(backend, &changes, args.dry_run);

            info!("mode={} top={}-{}@{},{} bottom={}-{}@{},{}",
                mode, want_top_on as i32, want_top_t, want_top_x, want_top_y, want_bottom_on as i32, want_bottom_t, want_bottom_x, want_bottom_y);
        }

        prev_mode = mode;

        if repeat > 0 {
            repeat -= 1;
            if repeat == 0 {
                break;
            }
        }

        thread::sleep(Duration::from_millis(args.poll_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kde_rotation_round_trips() {
        for t in ["normal", "90", "180", "270"] {
            let degrees = transform_degrees(t).unwrap();
            let flag = match kde_rotation_name(degrees) {
                "none" => 1,
                "left" => 2,
                "inverted" => 4,
                _ => 8,
            };
            assert_eq!(degrees_to_transform(kde_rotation_degrees(flag).unwrap()), t);
        }
    }

    #[test]
    fn tablet_flat_follows_orientation() {
        for (mode, want) in [
            ("Tablet:Flat:normal", "normal"),
            ("Tablet:Flat:leftup", "90"),
            ("Tablet:Flat:rightup", "270"),
            ("Tablet:Flat:bottomup", "180"),
        ] {
            assert_eq!(mode_transform(mode).0, want, "{mode}");
        }
    }

    #[test]
    fn tablet_canvas_forces_normal() {
        let (top, bottom, top_on, bottom_on) = mode_transform("Tablet:Canvas");
        assert_eq!((top.as_str(), bottom.as_str(), top_on, bottom_on), ("normal", "normal", true, false));
    }

    #[test]
    fn layout_offsets_by_panel_side() {
        let (.., top_x, top_y, bottom_x, bottom_y) = set_display_plan("Laptop:Propped", 1125);
        assert_eq!((top_x, top_y, bottom_x, bottom_y), (0, 0, 0, 1125));
        let (.., top_x, _, bottom_x, bottom_y) = set_display_plan("Book:Right", 1125);
        assert_eq!((top_x, bottom_x, bottom_y), (0, 1125, 0));
        let (.., top_x, _, bottom_x, _) = set_display_plan("Book:Left", 1125);
        assert_eq!((top_x, bottom_x), (1125, 0));
    }
}
