//! The screen grid: lines, button rectangles and the progress bar.
//!
//! Hit-testing uses the same rectangles the draw pass records. The paint code only
//! prints the lines.

use std::time::Duration;

use dsdamp_control::{Repeat, State, Status, Visualiser};

use super::model::{self, Dialog, Order, Pane, Ui};

/// One horizontal strip of cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Band {
    /// Left column.
    pub x: u16,
    /// Row.
    pub y: u16,
    /// Width in columns. Zero is not a target.
    pub w: u16,
}

/// What a cell is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Hit {
    /// Previous, play or pause, stop, next.
    Button(usize),
    /// A fraction of the current track, from 0 to 1.
    Progress(f32),
    /// A queue row.
    Playlist(usize),
    /// The output's name, which opens the list of outputs.
    Output,
    /// Nothing that takes a click.
    None,
}

/// A pointer event, already translated from the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pointer {
    /// Left button down.
    Down(u16, u16),
    /// Left button moving while down.
    Drag(u16, u16),
    /// Left button up.
    Up,
    /// Wheel. Negative is toward the top.
    Scroll(i32),
}

/// One frame. Every line is `width` columns.
#[derive(Debug)]
pub(crate) struct Frame {
    /// The text, top to bottom. Every line has the same column count.
    pub lines: Vec<String>,
    /// The progress bar, including its brackets.
    pub progress: Band,
    /// Previous, play or pause, stop, next.
    pub buttons: [Band; 4],
    /// The output's name in the status line.
    pub output: Band,
    /// First row of the list, help, outputs or dialog body.
    pub playlist_origin: u16,
    /// How many body rows were reserved.
    pub playlist_rows: u16,
    /// Scroll applied to that body.
    pub scroll: usize,
    /// Rows the body can address (queue length, or help lines).
    pub playlist_len: usize,
    /// The selected queue row, when it is on screen.
    pub cursor_line: Option<u16>,
    /// The body is the queue, so a click there selects a row.
    pub queue: bool,
}

/// Draws `state` into a grid of `width` by `height`.
pub(crate) fn draw(ui: &mut Ui, state: &State, vis: &Visualiser, width: u16, height: u16) -> Frame {
    ui.sync(state);
    let width = width.max(1);
    let height = height.max(1);
    let plan = plan(height);
    let cols = usize::from(width);
    let mut lines = vec![" ".repeat(cols); usize::from(height)];
    let (status, output) = status_line(state);
    put(&mut lines, plan.status, &status);
    let output = Band { y: plan.status, ..output };
    if let Some(y) = plan.track {
        put(&mut lines, y, &track_line(state));
    }
    let progress = place_slot(&mut lines, plan.progress, &place_progress(cols, state));
    let buttons = place_buttons(&mut lines, plan.transport, cols, state);
    if let Some(y) = plan.meter {
        put(&mut lines, y, &meter(vis));
    }
    let body = fill_body(ui, state, &mut lines, plan.list);
    if let Some(y) = plan.message {
        put(&mut lines, y, &message_line(ui));
    }
    Frame {
        lines,
        progress,
        buttons,
        output,
        playlist_origin: body.origin,
        playlist_rows: body.rows,
        scroll: body.scroll,
        playlist_len: body.len,
        cursor_line: body.cursor,
        queue: body.queue,
    }
}

/// Which cell `(x, y)` is.
pub(crate) fn hit(frame: &Frame, x: u16, y: u16) -> Hit {
    for (index, band) in frame.buttons.iter().enumerate() {
        if contains(*band, x, y) {
            return Hit::Button(index);
        }
    }
    if contains(frame.output, x, y) {
        return Hit::Output;
    }
    if contains(frame.progress, x, y) {
        let frac = if frame.progress.w <= 1 {
            0.0
        } else {
            f32::from(x - frame.progress.x) / f32::from(frame.progress.w - 1)
        };
        return Hit::Progress(frac.clamp(0.0, 1.0));
    }
    if frame.playlist_rows > 0
        && y >= frame.playlist_origin
        && y < frame.playlist_origin + frame.playlist_rows
    {
        let row = frame.scroll + usize::from(y - frame.playlist_origin);
        if frame.queue && row < frame.playlist_len {
            return Hit::Playlist(row);
        }
    }
    Hit::None
}

/// A click, drag or wheel on the frame that was just drawn.
pub(crate) fn on_pointer(ui: &mut Ui, state: &State, frame: &Frame, pointer: Pointer) -> Option<Order> {
    if let Pointer::Down(x, y) = pointer {
        if matches!(ui.pane, Pane::Main | Pane::Playlist | Pane::Outputs) && hit(frame, x, y) == Hit::Output {
            ui.toggle_outputs(state);
            return None;
        }
    }
    if ui.pane == Pane::Outputs {
        return ui.outputs_pointer(state, frame.playlist_origin, frame.playlist_rows, pointer);
    }
    if ui.pane == Pane::Find {
        return ui.find_pointer(state, frame.playlist_origin, frame.playlist_rows, pointer);
    }
    match pointer {
        Pointer::Up => {
            ui.dragging = false;
            None
        }
        Pointer::Scroll(delta) => {
            scroll(ui, state, frame, delta);
            None
        }
        Pointer::Down(x, y) => press(ui, state, frame, x, y, false),
        Pointer::Drag(x, y) => press(ui, state, frame, x, y, true),
    }
}

struct Body {
    origin: u16,
    rows: u16,
    scroll: usize,
    len: usize,
    cursor: Option<u16>,
    queue: bool,
}

struct Plan {
    status: u16,
    track: Option<u16>,
    progress: Option<u16>,
    transport: Option<u16>,
    meter: Option<u16>,
    list: Option<(u16, u16)>,
    message: Option<u16>,
}

fn plan(height: u16) -> Plan {
    if height < 2 {
        return Plan {
            status: 0,
            track: None,
            progress: None,
            transport: None,
            meter: None,
            list: None,
            message: None,
        };
    }
    let slots = height - 2;
    let want_progress = slots >= 1;
    let want_transport = slots >= 2;
    let want_list = slots >= 3;
    let reserved = u16::from(want_progress) + u16::from(want_transport) + u16::from(want_list);
    let mut extra = slots - reserved;
    let track = extra > 0;
    if track {
        extra -= 1;
    }
    let meter = extra > 0;
    if meter {
        extra -= 1;
    }
    let mut y = 1u16;
    let track_y = take(&mut y, track);
    let progress_y = take(&mut y, want_progress);
    let transport_y = take(&mut y, want_transport);
    let meter_y = take(&mut y, meter);
    let list = if want_list { Some((y, 1 + extra)) } else { None };
    Plan {
        status: 0,
        track: track_y,
        progress: progress_y,
        transport: transport_y,
        meter: meter_y,
        list,
        message: Some(height - 1),
    }
}

fn take(y: &mut u16, yes: bool) -> Option<u16> {
    if !yes {
        return None;
    }
    let row = *y;
    *y += 1;
    Some(row)
}

fn fill_body(ui: &mut Ui, state: &State, lines: &mut [String], list: Option<(u16, u16)>) -> Body {
    let Some((origin, rows)) = list else {
        return Body { origin: 0, rows: 0, scroll: 0, len: 0, cursor: None, queue: false };
    };
    let count = usize::from(rows);
    let width = lines.first().map_or(0, |line| columns(line));
    let pane = ui.pane.clone();
    match pane {
        Pane::Help => help_body(ui, lines, origin, count),
        Pane::Dialog(dialog) => {
            let text = match dialog {
                Dialog::FileInfo => ui.info.lines(state, width),
                Dialog::Quit | Dialog::Unavailable => dialog_lines(&dialog),
            };
            for (index, line) in text.into_iter().take(count).enumerate() {
                put(lines, origin + u16_from(index), &line);
            }
            Body { origin, rows, scroll: 0, len: 0, cursor: None, queue: false }
        }
        Pane::Outputs => {
            let (text, selected) = ui.outputs.lines(state, count);
            for (index, line) in text.iter().enumerate() {
                put(lines, origin + u16_from(index), line);
            }
            let cursor = selected.map(|row| origin + u16_from(row));
            Body { origin, rows, scroll: 0, len: 0, cursor, queue: false }
        }
        Pane::Find => {
            let (text, selected) = ui.find.lines(state, count, width);
            for (index, line) in text.iter().take(count).enumerate() {
                put(lines, origin + u16_from(index), line);
            }
            let cursor = selected.map(|row| origin + u16_from(row));
            Body { origin, rows, scroll: 0, len: 0, cursor, queue: false }
        }
        Pane::Main | Pane::Playlist => list_body(ui, state, lines, origin, rows, count),
    }
}

fn help_body(ui: &mut Ui, lines: &mut [String], origin: u16, count: usize) -> Body {
    let text = crate::keys::overlay("tui").unwrap_or_else(|err| err);
    let len = text.lines().count();
    ui.clamp_help(len, count);
    for (index, line) in text.lines().skip(ui.help_scroll).take(count).enumerate() {
        put(lines, origin + u16_from(index), line);
    }
    Body { origin, rows: u16_from(count), scroll: ui.help_scroll, len, cursor: None, queue: false }
}

fn list_body(ui: &mut Ui, state: &State, lines: &mut [String], origin: u16, rows: u16, count: usize) -> Body {
    ui.clamp_scroll(count, state.queue.len());
    if state.queue.is_empty() {
        put(lines, origin, "(empty)");
    } else {
        for index in 0..count {
            let row = ui.scroll + index;
            let Some(path) = state.queue.get(row) else { break };
            put(lines, origin + u16_from(index), &queue_row(ui, state, row, path));
        }
    }
    let cursor = if state.queue.is_empty() { None } else { cursor_line(ui, origin, count) };
    Body { origin, rows, scroll: ui.scroll, len: state.queue.len(), cursor, queue: true }
}

fn cursor_line(ui: &Ui, origin: u16, rows: usize) -> Option<u16> {
    if ui.cursor < ui.scroll || ui.cursor >= ui.scroll + rows {
        return None;
    }
    origin.checked_add(u16_from(ui.cursor - ui.scroll))
}

fn queue_row(ui: &Ui, state: &State, index: usize, path: &std::path::Path) -> String {
    let current = if state.index == Some(index) { '>' } else { ' ' };
    let mark = if ui.marks.contains(&index) { '*' } else { ' ' };
    if let Some(meta) = state.queue_meta.get(path) {
        let label = match &meta.artist {
            Some(a) if !a.is_empty() => format!("{a} - {}", meta.title),
            _ => meta.title.clone(),
        };
        format!("{current}{mark} {:3} {label} ({})", index + 1, clock(meta.duration))
    } else {
        let name =
            path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned());
        format!("{current}{mark} {:3} {name}", index + 1)
    }
}

fn dialog_lines(dialog: &Dialog) -> Vec<String> {
    let text = if *dialog == Dialog::Quit {
        ["Quit while playing?", "F10 quits. Esc stays."]
    } else {
        ["Not available yet.", "Esc closes."]
    };
    text.map(str::to_string).to_vec()
}

fn scroll(ui: &mut Ui, state: &State, frame: &Frame, delta: i32) {
    let rows = usize::from(frame.playlist_rows);
    match ui.pane {
        Pane::Help => {
            let lines = crate::keys::overlay("tui").map(|text| text.lines().count()).unwrap_or(0);
            ui.scroll_help(lines, rows, delta);
        }
        Pane::Main | Pane::Playlist => ui.scroll_list(state.queue.len(), rows, delta),
        Pane::Dialog(_) | Pane::Outputs | Pane::Find => {}
    }
}

fn press(ui: &mut Ui, state: &State, frame: &Frame, x: u16, y: u16, drag: bool) -> Option<Order> {
    if !matches!(ui.pane, Pane::Main | Pane::Playlist) {
        return None;
    }
    if drag && !ui.dragging {
        return None;
    }
    match hit(frame, x, y) {
        Hit::Progress(fraction) => {
            ui.dragging = true;
            Some(Order::Send(model::seek_fraction(state, fraction)))
        }
        Hit::Button(index) if !drag => model::button_command(index).map(Order::Send),
        Hit::Playlist(row) if !drag => {
            ui.select_row(row, state.queue.len());
            None
        }
        _ => None,
    }
}

fn place_slot(lines: &mut [String], y: Option<u16>, placed: &(String, Band)) -> Band {
    let Some(y) = y else { return Band::default() };
    let (text, mut band) = placed.clone();
    band.y = y;
    put(lines, y, &text);
    band
}

fn place_buttons(lines: &mut [String], y: Option<u16>, cols: usize, state: &State) -> [Band; 4] {
    let Some(y) = y else { return [Band::default(); 4] };
    let (text, mut bands) = place_transport(cols, state);
    for band in &mut bands {
        band.y = y;
    }
    put(lines, y, &text);
    bands
}

fn place_progress(width: usize, state: &State) -> (String, Band) {
    let prefix = format!("{} / {} ", clock(state.position), clock(duration(state)));
    let prefix_cols = columns(&prefix);
    if prefix_cols + 2 > width {
        return (prefix, Band::default());
    }
    let inner = width - prefix_cols - 2;
    let filled = filled(inner, state);
    let mut bar = String::from("[");
    for index in 0..inner {
        bar.push(if index < filled { '=' } else { '-' });
    }
    bar.push(']');
    let band = Band { x: u16_from(prefix_cols), y: 0, w: u16_from(inner + 2) };
    (format!("{prefix}{bar}"), band)
}

fn filled(inner: usize, state: &State) -> usize {
    let total = duration(state).as_secs_f64();
    if total <= 0.0 || inner == 0 {
        return 0;
    }
    let frac = (state.position.as_secs_f64() / total).clamp(0.0, 1.0);
    let cells = (frac * inner as f64).round();
    usize::try_from(cells as u64).unwrap_or(inner).min(inner)
}

fn place_transport(width: usize, state: &State) -> (String, [Band; 4]) {
    let labels =
        ["[prev]", if state.status == Status::Playing { "[pause]" } else { "[play]" }, "[stop]", "[next]"];
    let mut x = 0usize;
    let mut bands = [Band::default(); 4];
    let mut text = String::new();
    for (index, label) in labels.iter().enumerate() {
        let gap = usize::from(index > 0);
        if x + gap + label.len() > width {
            break;
        }
        if gap == 1 {
            text.push(' ');
            x += 1;
        }
        bands[index] = Band { x: u16_from(x), y: 0, w: u16_from(label.len()) };
        text.push_str(label);
        x += label.len();
    }
    let flags = flags(state);
    if x + 2 + columns(&flags) <= width {
        text.push_str("  ");
        text.push_str(&flags);
    }
    (text, bands)
}

fn flags(state: &State) -> String {
    format!(
        "vol {}  shuffle {}  repeat {}",
        volume_text(state),
        if state.shuffle { "on" } else { "off" },
        repeat_text(state.repeat)
    )
}

fn volume_text(state: &State) -> String {
    let db = if (state.volume_db - state.volume_db.round()).abs() < 0.05 {
        format!("{:.0} dB", state.volume_db)
    } else {
        format!("{:.1} dB", state.volume_db)
    };
    if state.muted { format!("muted ({db})") } else { db }
}

fn repeat_text(repeat: Repeat) -> &'static str {
    match repeat {
        Repeat::Off => "off",
        Repeat::All => "all",
        Repeat::One => "one",
        _ => "off",
    }
}

/// The status line, and where in it the output is.
fn status_line(state: &State) -> (String, Band) {
    let at = state.index.map(|index| index + 1).unwrap_or(0);
    let before = format!("{}  {at}/{}  ", status_word(state.status), state.queue.len());
    let opening = if state.switching_to.is_some() { ", opening another" } else { "" };
    let output = format!("[output: {}{opening}]", state.renderer);
    let band = Band { x: u16_from(columns(&before)), y: 0, w: u16_from(columns(&output)) };
    (before + &output, band)
}

fn status_word(status: Status) -> &'static str {
    match status {
        Status::Playing => "playing",
        Status::Paused => "paused",
        Status::Stopped => "stopped",
        _ => "stopped",
    }
}

fn track_line(state: &State) -> String {
    match &state.track {
        Some(track) => {
            let label = match &track.artist {
                Some(a) if !a.is_empty() => format!("{a} - {}", track.title),
                _ => track.title.clone(),
            };
            format!("{label}  {}", track.describe())
        }
        None => "no track".to_string(),
    }
}

fn meter(vis: &Visualiser) -> String {
    let quiet = vis.samples.is_empty() && vis.levels.iter().all(|level| *level == 0.0);
    if quiet {
        return "levels (quiet)".to_string();
    }
    let mut text = String::from("levels ");
    for level in vis.levels {
        text.push(glyph(level));
    }
    text
}

fn glyph(level: f32) -> char {
    if level >= 0.75 {
        '#'
    } else if level >= 0.5 {
        '+'
    } else if level >= 0.25 {
        ':'
    } else if level > 0.0 {
        '.'
    } else {
        ' '
    }
}

fn message_line(ui: &Ui) -> String {
    if !ui.message.is_empty() {
        return ui.message.clone();
    }
    match ui.pane {
        Pane::Help => "Esc closes help".to_string(),
        Pane::Dialog(_) => "Esc closes".to_string(),
        Pane::Outputs => "Enter plays there, Esc closes".to_string(),
        Pane::Find => "Enter plays the match, Esc closes".to_string(),
        Pane::Main | Pane::Playlist => "? help".to_string(),
    }
}

fn duration(state: &State) -> Duration {
    state.track.as_ref().map(|track| track.duration()).unwrap_or(Duration::ZERO)
}

fn clock(d: Duration) -> String {
    let secs = d.as_secs();
    let hours = secs / 3600;
    let mins = (secs % 3600) / 60;
    let rest = secs % 60;
    if hours > 0 { format!("{hours}:{mins:02}:{rest:02}") } else { format!("{mins}:{rest:02}") }
}

fn put(lines: &mut [String], y: u16, text: &str) {
    if let Some(line) = lines.get_mut(usize::from(y)) {
        let width = columns(line);
        *line = fit(text, width);
    }
}

fn contains(band: Band, x: u16, y: u16) -> bool {
    band.w > 0 && y == band.y && x >= band.x && x < band.x.saturating_add(band.w)
}

pub(crate) fn columns(text: &str) -> usize {
    text.chars().map(|ch| if ch.is_ascii() { 1 } else { 2 }).sum()
}

fn fit(text: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        if ch == '\n' || ch == '\r' {
            continue;
        }
        let w = if ch.is_ascii() { 1 } else { 2 };
        if used + w > width {
            break;
        }
        out.push(ch);
        used += w;
    }
    while used < width {
        out.push(' ');
        used += 1;
    }
    out
}

/// `text` broken into lines of at most `width` columns, without losing any of it. At least
/// one line.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = vec![String::new()];
    let mut used = 0;
    for ch in text.chars().filter(|ch| !ch.is_control()) {
        let w = if ch.is_ascii() { 1 } else { 2 };
        if used > 0 && used + w > width {
            lines.push(String::new());
            used = 0;
        }
        if let Some(line) = lines.last_mut() {
            line.push(ch);
        }
        used += w;
    }
    lines
}

/// The end of `text` that fits in `width` columns.
pub(crate) fn tail(text: &str, width: usize) -> &str {
    let mut used = 0;
    for (at, ch) in text.char_indices().rev() {
        used += if ch.is_ascii() { 1 } else { 2 };
        if used > width {
            return &text[at + ch.len_utf8()..];
        }
    }
    text
}

fn u16_from(n: usize) -> u16 {
    u16::try_from(n).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use dsdamp_control::{Command, Visualiser};

    use super::{Hit, Pointer, columns, draw, hit, on_pointer};
    use crate::tui::model::{self, Order, Ui};

    fn sample() -> dsdamp_control::State {
        model::sample_playing()
    }

    #[test]
    fn a_wide_screen_shows_transport_playlist_and_levels() {
        let state = sample();
        let mut ui = Ui::default();
        let mut vis = Visualiser::default();
        vis.samples.push(0.2);
        vis.levels[0] = 1.0;
        let frame = draw(&mut ui, &state, &vis, 80, 24);
        let screen = frame.lines.join("\n");
        assert!(screen.contains("playing"), "{screen}");
        assert!(screen.contains("[pause]"), "{screen}");
        assert!(screen.contains("vol 0 dB"), "{screen}");
        assert!(screen.contains("shuffle off"), "{screen}");
        assert!(screen.contains("levels #"), "{screen}");
        let row = frame.lines.iter().find(|line| line.contains("tone.wav")).expect("playlist row");
        assert!(row.starts_with("> "), "{row}");
        assert!(frame.playlist_rows > 1);
        for line in &frame.lines {
            assert_eq!(columns(line), 80);
        }
    }

    #[test]
    fn clicks_hit_the_buttons_the_bar_and_a_row() {
        let state = sample();
        let mut ui = Ui::default();
        let frame = draw(&mut ui, &state, &Visualiser::default(), 80, 24);
        let prev = frame.buttons[0];
        assert_eq!(hit(&frame, prev.x, prev.y), Hit::Button(0));
        let bar = frame.progress;
        assert!(bar.w > 1, "{bar:?}");
        assert_eq!(hit(&frame, bar.x, bar.y), Hit::Progress(0.0));
        assert_eq!(hit(&frame, bar.x + bar.w - 1, bar.y), Hit::Progress(1.0));
        assert_eq!(hit(&frame, 0, frame.playlist_origin), Hit::Playlist(0));
        let next = frame.buttons[3];
        assert_eq!(
            on_pointer(&mut ui, &state, &frame, Pointer::Down(next.x, next.y)),
            Some(Order::Send(Command::Next))
        );
    }

    #[test]
    fn dragging_the_bar_seeks_and_a_bare_drag_does_not() {
        let state = sample();
        let mut ui = Ui::default();
        let frame = draw(&mut ui, &state, &Visualiser::default(), 80, 24);
        let bar = frame.progress;
        assert_eq!(on_pointer(&mut ui, &state, &frame, Pointer::Drag(bar.x, bar.y)), None);
        let order = on_pointer(&mut ui, &state, &frame, Pointer::Down(bar.x + bar.w - 1, bar.y));
        assert_eq!(order, Some(Order::Send(Command::Seek(Duration::from_secs(1)))));
        assert!(ui.dragging);
        on_pointer(&mut ui, &state, &frame, Pointer::Up);
        assert!(!ui.dragging);
    }

    #[test]
    fn the_wheel_scrolls_the_queue() {
        let state = sample();
        let mut ui = Ui::default();
        let frame = draw(&mut ui, &state, &Visualiser::default(), 80, 8);
        assert!(usize::from(frame.playlist_rows) < state.queue.len());
        on_pointer(&mut ui, &state, &frame, Pointer::Scroll(1));
        assert_eq!(ui.scroll, 1);
    }

    #[test]
    fn a_narrow_screen_stays_inside_its_columns() {
        let state = sample();
        let mut ui = Ui::default();
        let frame = draw(&mut ui, &state, &Visualiser::default(), 12, 4);
        assert_eq!(frame.lines.len(), 4);
        for line in &frame.lines {
            assert_eq!(columns(line), 12, "{line:?}");
        }
    }

    #[test]
    fn queue_row_shows_meta_for_sacd_tracks() {
        let mut state = sample();
        let path = std::path::PathBuf::from("/music/disc.iso#sacd:stereo:1");
        state.queue = vec![path.clone()];
        state.queue_meta.insert(
            path,
            dsdamp_control::QueueMeta::new("Opening", Some("Soloist".to_owned()), Duration::from_secs(125)),
        );
        let mut ui = Ui::default();
        let frame = draw(&mut ui, &state, &Visualiser::default(), 80, 24);
        let row = frame.lines.iter().find(|line| line.contains("Soloist - Opening")).expect("sacd row");
        assert!(row.contains("(2:05)"), "{row}");
    }
}
