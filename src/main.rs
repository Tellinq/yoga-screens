use std::process::Command;
use std::thread;
use std::time::Duration;
use clap::Parser;
use log::{debug, info, LevelFilter};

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

    #[arg(long, action, help = "Do not execute niri commands, only print actions")]
    dry_run: bool,

    #[arg(long, default_value = "info", help = "info|debug")]
    log_level: String,
}

#[derive(Debug, Clone)]
struct DisplayState {
    on: bool,
    transform: String,
    logical_position: (i32, i32),
    logical_size: (i32, i32),
}

fn read_niri_outputs() -> (DisplayState, DisplayState) {
    let output = Command::new("niri").arg("msg").arg("outputs").output().ok();
    let stdout = output.as_ref().map(|o| String::from_utf8_lossy(&o.stdout).to_string()).unwrap_or_default();

    let mut edp1 = DisplayState { on: false, transform: "normal".to_string(), logical_position: (0, 0), logical_size: (0, 0) };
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

fn map_orientation_to_transform(orient: &str) -> String {
    match orient.to_lowercase().as_str() {
        "normal" | "top-up" | "up" => "normal".to_string(),
        "left-up" | "left" => "90".to_string(),
        "right-up" | "right" => "270".to_string(),
        "bottom-up" | "bottom" | "inverted" => "180".to_string(),
        _ => "__".to_string(),  // Placeholder
    }
}

fn mode_transform(mode: &str) -> (String, String, bool, bool) {
    let (mut top_t, mut bottom_t, mut top_on, mut bottom_on) = ("__".to_string(), "__".to_string(), true, true);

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

fn set_display_plan(mode: &str) -> (bool, bool, String, String, i32, i32, i32, i32) {
    let (mut top_t, mut bottom_t, top_on, bottom_on) = mode_transform(mode);
    if top_t == "__" { top_t = String::new(); }
    if bottom_t == "__" { bottom_t = String::new(); }

    let (mut top_x, mut top_y, mut bottom_x, mut bottom_y) = (0, 0, 0, 900);
    if mode.to_lowercase().contains("book:right") {
        bottom_x = 900;
        bottom_y = 0;
    } else if mode.to_lowercase().contains("book:left") {
        top_x = 900;
        top_y = 0;
        bottom_x = 0;
        bottom_y = 0;
    }

    (top_on, bottom_on, top_t, bottom_t, top_x, top_y, bottom_x, bottom_y)
}

fn apply_output(display: &str, action: Option<&str>, transform: Option<&str>, pos: Option<(i32, i32)>, dry_run: bool) {
    if dry_run {
        if let Some(a) = action {
            info!("Would run: niri msg output {} {}", display, a);
        }
        if let Some(t) = transform {
            info!("Would run: niri msg output {} transform {}", display, t);
        }
        if let Some((x, y)) = pos {
            info!("Would run: niri msg output {} position set {} {}", display, x, y);
        }
    } else {
        if let Some(a) = action {
            if a == "on" || a == "off" {
                Command::new("niri").args(["msg", "output", display, a]).output().ok();
            }
        }
        if let Some(t) = transform {
            if ["normal", "90", "180", "270"].contains(&t) {
                Command::new("niri").args(["msg", "output", display, "transform", t]).output().ok();
            } else {
                info!("Skipping invalid transform '{}' for {}", t, display);
            }
        }
        if let Some((x, y)) = pos {
            Command::new("niri").args(["msg", "output", display, "position", "set", &x.to_string(), &y.to_string()]).output().ok();
        }
    }
}

fn main() {
    let mut args = Args::parse();
    if args.once {
        args.repeat = 1;
    }

    env_logger::builder().filter_level(if args.log_level == "debug" { LevelFilter::Debug } else { LevelFilter::Info }).init();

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

        let (edp1, edp2) = read_niri_outputs();
        debug!("read_niri: top_on={} bottom_on={} top_transform={} bottom_transform={} top_pos={:?} bottom_pos={:?}",
            edp1.on, edp2.on, edp1.transform, edp2.transform, edp1.logical_position, edp2.logical_position);

        if mode == prev_mode {
            debug!("mode unchanged ({}); skipping display commands", mode);
        } else {
            let (want_top_on, want_bottom_on, want_top_t, want_bottom_t, want_top_x, want_top_y, want_bottom_x, want_bottom_y) =
                set_display_plan(&mode);

            // Force eDP-2 off in Stand/Tablet
            if mode == "Stand" || mode.starts_with("Tablet:") {
                apply_output("eDP-2", Some("off"), None, None, args.dry_run);
            }

            // Apply top (eDP-1)
            if edp1.on != want_top_on {
                apply_output("eDP-1", Some(if want_top_on { "on" } else { "off" }), None, None, args.dry_run);
            }
            if want_top_on {
                if !want_top_t.is_empty() {
                    apply_output("eDP-1", None, Some(&want_top_t), None, args.dry_run);
                }
                if edp1.logical_position != (want_top_x, want_top_y) {
                    apply_output("eDP-1", None, None, Some((want_top_x, want_top_y)), args.dry_run);
                }
            }

            // Apply bottom (eDP-2)
            if edp2.on != want_bottom_on {
                apply_output("eDP-2", Some(if want_bottom_on { "on" } else { "off" }), None, None, args.dry_run);
            }
            if want_bottom_on {
                if !want_bottom_t.is_empty() {
                    apply_output("eDP-2", None, Some(&want_bottom_t), None, args.dry_run);
                }
                if edp2.logical_position != (want_bottom_x, want_bottom_y) {
                    apply_output("eDP-2", None, None, Some((want_bottom_x, want_bottom_y)), args.dry_run);
                }
            }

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